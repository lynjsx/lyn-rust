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
use std::sync::{Arc, RwLock};

use crate::db::{Connection, SqlValue};
use crate::json::Json;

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
        }
    }

    /// Attaches SQLite persistence and creates the 7 `lyn_*` RBAC tables, loading any existing records.
    pub fn attach_db(&self, db: Connection) -> Result<(), String> {
        db.exec(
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
        )?;

        let mut g = self.inner.write().unwrap();
        g.db = Some(db.clone());
        drop(g);
        self.reload_from_db(&db)
    }

    fn reload_from_db(&self, db: &Connection) -> Result<(), String> {
        let mut g = self.inner.write().unwrap();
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
                if let Some(grp) = g.groups.get_mut(gid) {
                    if !grp.role_ids.contains(rid) {
                        grp.role_ids.push(*rid);
                    }
                }
            }
        }
        g.user_roles.clear();
        for r in db.query("SELECT user_id, role_id FROM lyn_user_roles", &[])? {
            if let (Some(SqlValue::Text(uid)), Some(SqlValue::Int(rid))) = (r.get("user_id"), r.get("role_id")) {
                g.user_roles.entry(uid.clone()).or_default().insert(*rid);
            }
        }
        Ok(())
    }

    pub fn define(&self, key: &str, label: &str, group: &str, description: &str, source_file: &str) {
        let mut g = self.inner.write().unwrap();
        let lbl = if label.is_empty() { humanize_key(key) } else { label.to_string() };
        let grp = if group.is_empty() { category_of(key) } else { group.to_string() };
        if let Some(db) = &g.db {
            let _ = db.execute(
                "INSERT INTO lyn_permission_objects (perm_key, label, grp, description, source_file) VALUES (?, ?, ?, ?, ?) ON CONFLICT(perm_key) DO UPDATE SET label=excluded.label, grp=excluded.grp, description=excluded.description",
                &[
                    SqlValue::from(key),
                    SqlValue::from(lbl.as_str()),
                    SqlValue::from(grp.as_str()),
                    SqlValue::from(description),
                    SqlValue::from(source_file),
                ],
            );
        }
        g.objects.insert(
            key.to_string(),
            PermissionObject {
                key: key.to_string(),
                label: lbl,
                group: grp,
                description: description.to_string(),
                source_file: source_file.to_string(),
            },
        );
    }

    /// Forgets a permission that was defined by `source`.
    pub fn undefine(&self, key: &str, source: &str) -> Result<(), String> {
        let mut g = self.inner.write().unwrap();
        match g.objects.get(key) {
            None => return Err(format!("There is no permission {:?}", key)),
            Some(o) if o.source_file != source => return Err(format!("{:?} comes from the app's code ({})", key, o.source_file)),
            Some(_) => {}
        }
        if let Some(db) = &g.db {
            db.execute("DELETE FROM lyn_permission_objects WHERE perm_key = ?", &[SqlValue::from(key)])?;
        }
        g.objects.remove(key);
        Ok(())
    }

    /// Whether roles and groups are kept in a database.
    pub fn is_persistent(&self) -> bool {
        self.inner.read().unwrap().db.is_some()
    }

    pub fn role_by_slug(&self, slug: &str) -> Option<Role> {
        self.inner.read().unwrap().roles.values().find(|r| r.slug == slug).cloned()
    }

    /// A role that has just this permission, such as `*`.
    pub fn role_with(&self, key: &str) -> Option<Role> {
        self.inner.read().unwrap().roles.values().find(|r| r.permissions.iter().any(|p| p == key)).cloned()
    }

    /// The roles a user has directly, not through a group.
    pub fn roles_of(&self, user_id: &str) -> Vec<i64> {
        self.inner.read().unwrap().user_roles.get(user_id).map_or(Vec::new(), |r| r.iter().copied().collect())
    }

    /// The roles a user has, directly or through a group.
    pub fn roles_for(&self, user_id: &str) -> Vec<Role> {
        let g = self.inner.read().unwrap();
        let mut ids: BTreeSet<i64> = g.user_roles.get(user_id).cloned().unwrap_or_default();
        ids.extend(g.groups.values().filter(|x| x.members.iter().any(|m| m == user_id)).flat_map(|x| x.role_ids.iter().copied()));
        ids.iter().filter_map(|id| g.roles.get(id).cloned()).collect()
    }

    pub fn objects(&self) -> Vec<PermissionObject> {
        self.inner.read().unwrap().objects.values().cloned().collect()
    }

    pub fn roles(&self) -> Vec<Role> {
        self.inner.read().unwrap().roles.values().cloned().collect()
    }

    pub fn user_groups(&self) -> Vec<UserGroup> {
        self.inner.read().unwrap().groups.values().cloned().collect()
    }

    /// Every user who has a role or is in a group.
    pub fn known_users(&self) -> Vec<String> {
        let g = self.inner.read().unwrap();
        let mut all: BTreeSet<String> = g.user_roles.iter().filter(|(_, r)| !r.is_empty()).map(|(u, _)| u.clone()).collect();
        all.extend(g.groups.values().flat_map(|g| g.members.iter().cloned()));
        all.into_iter().collect()
    }

    pub fn create_role(&self, name: &str, slug: &str, description: &str) -> Result<Role, String> {
        let mut g = self.inner.write().unwrap();
        let clean_slug = if slug.is_empty() { slugify(name) } else { slug.to_string() };
        if g.roles.values().any(|r| r.slug == clean_slug) {
            return Err(format!("There is a role {:?} already", clean_slug));
        }
        let id = if let Some(db) = &g.db {
            let (_, rowid) = db.execute(
                "INSERT INTO lyn_roles (name, slug, description) VALUES (?, ?, ?)",
                &[SqlValue::from(name), SqlValue::from(clean_slug.as_str()), SqlValue::from(description)],
            )?;
            rowid
        } else {
            let id = g.next_role_id;
            g.next_role_id += 1;
            id
        };
        let role = Role {
            id,
            name: name.to_string(),
            slug: clean_slug,
            description: description.to_string(),
            permissions: Vec::new(),
        };
        g.roles.insert(id, role.clone());
        Ok(role)
    }

    /// Changes what is given of a role.
    pub fn update_role(&self, role_id: i64, name: Option<&str>, slug: Option<&str>, description: Option<&str>) -> Result<(), String> {
        let mut g = self.inner.write().unwrap();
        let mut role = g.roles.get(&role_id).cloned().ok_or_else(|| format!("Role #{} not found", role_id))?;
        if let Some(n) = name {
            if n.trim().is_empty() {
                return Err("A role needs a name".into());
            }
            role.name = n.to_string();
        }
        if let Some(s) = slug.filter(|s| !s.is_empty()) {
            role.slug = s.to_string();
        }
        if let Some(d) = description {
            role.description = d.to_string();
        }
        if g.roles.values().any(|r| r.id != role_id && r.slug == role.slug) {
            return Err(format!("There is a role {:?} already", role.slug));
        }
        if let Some(db) = &g.db {
            db.execute(
                "UPDATE lyn_roles SET name = ?, slug = ?, description = ? WHERE id = ?",
                &[SqlValue::from(role.name.as_str()), SqlValue::from(role.slug.as_str()), SqlValue::from(role.description.as_str()), SqlValue::Int(role_id)],
            )?;
        }
        g.roles.insert(role_id, role);
        Ok(())
    }

    pub fn delete_role(&self, role_id: i64) -> Result<(), String> {
        let mut g = self.inner.write().unwrap();
        if let Some(db) = &g.db {
            db.execute("DELETE FROM lyn_role_permissions WHERE role_id = ?", &[SqlValue::Int(role_id)])?;
            db.execute("DELETE FROM lyn_group_roles WHERE role_id = ?", &[SqlValue::Int(role_id)])?;
            db.execute("DELETE FROM lyn_user_roles WHERE role_id = ?", &[SqlValue::Int(role_id)])?;
            db.execute("DELETE FROM lyn_roles WHERE id = ?", &[SqlValue::Int(role_id)])?;
        }
        g.roles.remove(&role_id);
        for grp in g.groups.values_mut() {
            grp.role_ids.retain(|r| *r != role_id);
        }
        for set in g.user_roles.values_mut() {
            set.remove(&role_id);
        }
        Ok(())
    }

    pub fn set_role_permissions(&self, role_id: i64, mut perms: Vec<String>) -> Result<(), String> {
        let mut seen = BTreeSet::new();
        perms.retain(|p| seen.insert(p.clone())); // (one named twice is held once, as in the database)
        let mut g = self.inner.write().unwrap();
        if !g.roles.contains_key(&role_id) {
            return Err(format!("Role #{} not found", role_id));
        }
        if let Some(db) = &g.db {
            db.execute("DELETE FROM lyn_role_permissions WHERE role_id = ?", &[SqlValue::Int(role_id)])?;
            for p in &perms {
                db.execute(
                    "INSERT OR IGNORE INTO lyn_role_permissions (role_id, perm_key) VALUES (?, ?)",
                    &[SqlValue::Int(role_id), SqlValue::from(p.as_str())],
                )?;
            }
        }
        if let Some(role) = g.roles.get_mut(&role_id) {
            role.permissions = perms;
        }
        Ok(())
    }

    pub fn create_user_group(&self, name: &str, slug: &str, description: &str) -> Result<UserGroup, String> {
        let mut g = self.inner.write().unwrap();
        let clean_slug = if slug.is_empty() { slugify(name) } else { slug.to_string() };
        let id = if let Some(db) = &g.db {
            let (_, rowid) = db.execute(
                "INSERT INTO lyn_user_groups (name, slug, description) VALUES (?, ?, ?)",
                &[SqlValue::from(name), SqlValue::from(clean_slug.as_str()), SqlValue::from(description)],
            )?;
            rowid
        } else {
            let id = g.next_group_id;
            g.next_group_id += 1;
            id
        };
        let grp = UserGroup {
            id,
            name: name.to_string(),
            slug: clean_slug,
            description: description.to_string(),
            members: Vec::new(),
            role_ids: Vec::new(),
        };
        g.groups.insert(id, grp.clone());
        Ok(grp)
    }

    /// Changes what is given of a group.
    pub fn update_user_group(&self, group_id: i64, name: Option<&str>, description: Option<&str>) -> Result<(), String> {
        let mut g = self.inner.write().unwrap();
        let mut grp = g.groups.get(&group_id).cloned().ok_or_else(|| format!("User group #{} not found", group_id))?;
        if let Some(n) = name {
            if n.trim().is_empty() {
                return Err("A group needs a name".into());
            }
            grp.name = n.to_string();
        }
        if let Some(d) = description {
            grp.description = d.to_string();
        }
        if let Some(db) = &g.db {
            db.execute("UPDATE lyn_user_groups SET name = ?, description = ? WHERE id = ?", &[SqlValue::from(grp.name.as_str()), SqlValue::from(grp.description.as_str()), SqlValue::Int(group_id)])?;
        }
        g.groups.insert(group_id, grp);
        Ok(())
    }

    /// The roles of a group, instead of those it has.
    pub fn set_group_roles(&self, group_id: i64, role_ids: &[i64]) -> Result<(), String> {
        {
            let mut g = self.inner.write().unwrap();
            if let Some(no) = role_ids.iter().find(|r| !g.roles.contains_key(r)) {
                return Err(format!("Role #{} not found", no));
            }
            if let Some(db) = &g.db {
                db.execute("DELETE FROM lyn_group_roles WHERE group_id = ?", &[SqlValue::Int(group_id)])?;
            }
            g.groups.get_mut(&group_id).ok_or_else(|| format!("Group #{} not found", group_id))?.role_ids.clear();
        }
        role_ids.iter().try_for_each(|r| self.assign_role_to_group(group_id, *r))
    }

    /// The members of a group, instead of those it has.
    pub fn set_group_members(&self, group_id: i64, user_ids: &[String]) -> Result<(), String> {
        let before = self.inner.read().unwrap().groups.get(&group_id).map(|g| g.members.clone()).ok_or_else(|| format!("User group #{} not found", group_id))?;
        for u in before.iter().filter(|u| !user_ids.contains(u)) {
            self.remove_user_from_group(group_id, u)?;
        }
        user_ids.iter().try_for_each(|u| self.add_user_to_group(group_id, u))
    }

    pub fn delete_user_group(&self, group_id: i64) -> Result<(), String> {
        let mut g = self.inner.write().unwrap();
        if let Some(db) = &g.db {
            db.execute("DELETE FROM lyn_user_group_members WHERE group_id = ?", &[SqlValue::Int(group_id)])?;
            db.execute("DELETE FROM lyn_group_roles WHERE group_id = ?", &[SqlValue::Int(group_id)])?;
            db.execute("DELETE FROM lyn_user_groups WHERE id = ?", &[SqlValue::Int(group_id)])?;
        }
        g.groups.remove(&group_id);
        Ok(())
    }

    pub fn add_user_to_group(&self, group_id: i64, user_id: &str) -> Result<(), String> {
        let mut g = self.inner.write().unwrap();
        let Some(grp) = g.groups.get_mut(&group_id) else {
            return Err(format!("User group #{} not found", group_id));
        };
        if !grp.members.iter().any(|u| u == user_id) {
            grp.members.push(user_id.to_string());
        }
        if let Some(db) = &g.db {
            db.execute(
                "INSERT OR IGNORE INTO lyn_user_group_members (group_id, user_id) VALUES (?, ?)",
                &[SqlValue::Int(group_id), SqlValue::from(user_id)],
            )?;
        }
        Ok(())
    }

    pub fn remove_user_from_group(&self, group_id: i64, user_id: &str) -> Result<(), String> {
        let mut g = self.inner.write().unwrap();
        if let Some(grp) = g.groups.get_mut(&group_id) {
            grp.members.retain(|u| u != user_id);
        }
        if let Some(db) = &g.db {
            db.execute(
                "DELETE FROM lyn_user_group_members WHERE group_id = ? AND user_id = ?",
                &[SqlValue::Int(group_id), SqlValue::from(user_id)],
            )?;
        }
        Ok(())
    }

    pub fn assign_role_to_group(&self, group_id: i64, role_id: i64) -> Result<(), String> {
        let mut g = self.inner.write().unwrap();
        if !g.roles.contains_key(&role_id) {
            return Err(format!("Role #{} not found", role_id));
        }
        let Some(grp) = g.groups.get_mut(&group_id) else {
            return Err(format!("Group #{} not found", group_id));
        };
        if !grp.role_ids.contains(&role_id) {
            grp.role_ids.push(role_id);
        }
        if let Some(db) = &g.db {
            db.execute(
                "INSERT OR IGNORE INTO lyn_group_roles (group_id, role_id) VALUES (?, ?)",
                &[SqlValue::Int(group_id), SqlValue::Int(role_id)],
            )?;
        }
        Ok(())
    }

    pub fn assign_role_to_user(&self, user_id: &str, role_id: i64) -> Result<(), String> {
        let mut g = self.inner.write().unwrap();
        if !g.roles.contains_key(&role_id) {
            return Err(format!("Role #{} not found", role_id));
        }
        g.user_roles.entry(user_id.to_string()).or_default().insert(role_id);
        if let Some(db) = &g.db {
            db.execute(
                "INSERT OR IGNORE INTO lyn_user_roles (user_id, role_id) VALUES (?, ?)",
                &[SqlValue::from(user_id), SqlValue::Int(role_id)],
            )?;
        }
        Ok(())
    }

    /// Computes all effective granted permission keys for `user_id` (direct roles + group roles).
    pub fn effective_permissions(&self, user_id: &str) -> Vec<String> {
        let g = self.inner.read().unwrap();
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
        let g = self.inner.read().unwrap();
        (g.roles.len(), g.objects.len(), g.groups.len())
    }

    /// Serializes the full RBAC state for the Admin Console `#rbac` API.
    pub fn snapshot_json(&self) -> Json {
        let g = self.inner.read().unwrap();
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
}
