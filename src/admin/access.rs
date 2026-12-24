//! Access Control in the Admin Console: roles, user groups, Permission Objects, and what a user may do.
//!
//! Being let in to the Console isn't enough for it: whoever has only the Console's ability could give themselves `*`. It is
//! for administrators, and for holders of `admin.rbac`, who can hand out only what they hold.

use std::collections::{BTreeMap, BTreeSet};

use super::{only, refused, AdminPanel};
use crate::auth::permissions::{category_of, humanize_key, perm_matches, LOST};
use crate::auth::{Permissions, Role, UserGroup};
use crate::dev::people::Person;
use crate::http::{Request, Response};
use crate::http::fields::{row_id, Fields};
use crate::json::Json;
use crate::sync::Held;

/// An account of the app, for the Console to show and to put in groups.
#[derive(Debug, Clone, Default)]
pub struct ConsoleUser {
    /// What `Setup::user` gives for this user
    pub id: String,
    pub name: String,
    pub email: String,
}

/// A place in the app's code that asks for a permission.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct PermissionSource {
    pub key: &'static str,
    /// `jsx_tag`, `jsx_component`, `jsx_flow`, `component_body`, `component_attr` or `function_attr`
    pub kind: &'static str,
    pub tag: &'static str,
    /// The function it is in
    pub component: &'static str,
    pub file: &'static str,
    pub line: usize,
}

/// Where a Permission Object comes from that was made in the Console.
const CUSTOM: &str = "admin";
const ABILITY: &str = "admin.rbac";

fn ok(name: &str, value: Json) -> Response {
    Response::json(200, &Json::from_pairs([("ok", Json::Bool(true)), (name, value)]))
}

fn sorted<T>(mut list: Vec<T>, by: impl Fn(&T) -> String) -> Vec<T> {
    list.sort_by_cached_key(|x| by(x).to_lowercase());
    list
}

fn role_json(r: &Role, groups: &[UserGroup]) -> Json {
    let of: Vec<i64> = groups.iter().filter(|g| g.role_ids.contains(&r.id)).map(|g| g.id).collect();
    Json::from_pairs([
        ("id", Json::Int(r.id)),
        ("slug", Json::from(r.slug.as_str())),
        ("name", Json::from(r.name.as_str())),
        ("description", Json::from(r.description.as_str())),
        // (the roles that lyn-php makes itself: here the app names its own)
        ("isSystem", Json::Bool(false)),
        ("permissions", Json::from(sorted(r.permissions.clone(), String::clone))),
        ("permissionCount", Json::from(r.permissions.len())),
        ("groupCount", Json::from(of.len())),
        ("groupIds", Json::Array(of.into_iter().map(Json::Int).collect())),
    ])
}

fn group_json(g: &UserGroup, roles: &[Role]) -> Json {
    let mine: Vec<&Role> = roles.iter().filter(|r| g.role_ids.contains(&r.id)).collect();
    let keys: BTreeSet<String> = mine.iter().flat_map(|r| r.permissions.iter().cloned()).collect();
    Json::from_pairs([
        ("id", Json::Int(g.id)),
        ("slug", Json::from(g.slug.as_str())),
        ("name", Json::from(g.name.as_str())),
        ("description", Json::from(g.description.as_str())),
        ("roleIds", Json::Array(g.role_ids.iter().map(|i| Json::Int(*i)).collect())),
        ("roles", Json::Array(mine.iter().map(|r| Json::from_pairs([
            ("id", Json::Int(r.id)), ("slug", Json::from(r.slug.as_str())), ("name", Json::from(r.name.as_str())), ("permissionCount", Json::from(r.permissions.len())),
        ])).collect())),
        ("memberIds", Json::from(g.members.clone())),
        ("memberCount", Json::from(g.members.len())),
        ("effectivePermissions", Json::from(keys.into_iter().collect::<Vec<_>>())),
    ])
}

impl AdminPanel {
    /// Where the app's code asks for permissions, for Access Control to show.
    pub fn set_permission_sources(&self, sources: Vec<PermissionSource>) {
        *self.sources.write().held() = sources;
    }

    pub(super) fn api_rbac(&self, what: &str, req: &Request) -> Response {
        let perms = self.permissions.read().held().clone();
        // (`None`: may do everything)
        let limits = self.limits(req, &perms);
        if limits.is_some() && !self.console_user(req).is_some_and(|u| self.has_as(req, &u, ABILITY)) {
            return refused(403, format!("Access Control is for administrators and accounts with the '{}' permission.", ABILITY));
        }
        let changes = matches!(what, "rbac/roles" | "rbac/groups" | "rbac/permissions");
        match (changes, req.method.as_str()) {
            (false, "GET") | (true, "POST" | "DELETE") => {}
            (false, _) => return only("GET"),
            (true, _) => return only("POST, DELETE"),
        }
        if !perms.is_readable() {
            return refused(503, LOST); // (what is known from before may be over)
        }
        match what {
            "rbac" => self.rbac_state(&perms),
            "rbac/inspect" => self.inspect(&perms, req),
            _ => self.change_access(what, req, &perms, &limits).unwrap_or_else(|e| e),
        }
    }

    fn change_access(&self, what: &str, req: &Request, perms: &Permissions, limits: &Option<Vec<String>>) -> Result<Response, Response> {
        let body = Fields::of(req)?;
        let delete = req.method == "DELETE";
        let new = (!delete).then_some(&body);
        // (what goes may be named in the address too)
        let asked = |name: &str| req.query_param(name).filter(|_| delete).unwrap_or("");
        if what == "rbac/permissions" {
            let key = Some(body.text("key")?).filter(|k| !k.is_empty()).unwrap_or_else(|| asked("key").trim().to_string());
            if delete && key.is_empty() {
                return Err(refused(400, "Permission key is required"));
            }
            return self.change_permission(req, perms, limits, new, &key);
        }
        let id = match body.row("id")? {
            None if !asked("id").trim().is_empty() => row_id(asked("id"), "id")?,
            id => id,
        };
        let roles = what == "rbac/roles";
        if delete && id.is_none() {
            return Err(refused(400, if roles { "Role id is required" } else { "User group id is required" }));
        }
        let id = id.unwrap_or(0);
        if roles { self.change_role(req, perms, limits, id, new) } else { self.change_group(req, perms, limits, id, new) }
    }

    /// Who uses the Console: the app's user, or whom somebody signed in to it as.
    fn console_user(&self, req: &Request) -> Option<String> {
        self.app_user(req).or_else(|| self.session_user(req))
    }

    /// What somebody who isn't an administrator may hand out, which is what they hold; `None` for an administrator.
    fn limits(&self, req: &Request, perms: &Permissions) -> Option<Vec<String>> {
        if !self.has_guard() && self.ability().is_none() {
            return None; // LYN_ADMIN_PASSWORD, the app's own sign-in, an administrator's account, or this computer
        }
        if self.session(req).is_some_and(|s| s.how == super::signin::How::Password) {
            return None;
        }
        let Some(user) = self.console_user(req) else {
            // (a guard that lets somebody in without saying who it is)
            return if self.has_guard() { None } else { Some(Vec::new()) };
        };
        let roles = self.people.read().held().find(&user).map(|p| p.role).unwrap_or_default();
        if self.is_administrator(&user, &roles) || self.has_as(req, &user, "admin") {
            return None;
        }
        Some(perms.effective_permissions(&user))
    }

    /// Why nothing was changed: something isn't there or is taken (422), or the database failed.
    fn not_made(&self, req: &Request, e: String) -> Response {
        if e.ends_with(" not found.") || e.ends_with(" already") || e.ends_with(" needs a name") { refused(422, e) } else { self.failed(req, e) }
    }

    fn change_permission(&self, req: &Request, perms: &Permissions, limits: &Option<Vec<String>>, body: Option<&Fields>, key: &str) -> Result<Response, Response> {
        let key = key.to_ascii_lowercase();
        // (to remove one takes it away from every role that has it)
        grantable(limits, std::slice::from_ref(&key))?;
        let Some(body) = body else {
            let there = perms.objects().iter().any(|o| o.key == key && o.source_file == CUSTOM);
            if there {
                perms.undefine(&key, CUSTOM).map_err(|e| self.not_made(req, e))?;
            }
            return Ok(ok("deleted", Json::Bool(there)));
        };
        let fits = key.len() <= 189 && key.starts_with(|c: char| c.is_ascii_alphanumeric()) && key.bytes().all(|b| b.is_ascii_alphanumeric() || b"._:*-".contains(&b));
        if !fits {
            return Err(refused(422, format!("Invalid permission key '{}'. Use lowercase letters, numbers, dots, colons, underscores, or hyphens (e.g. 'tasks.delete').", key)));
        }
        if perms.objects().iter().any(|o| o.key == key && o.source_file != CUSTOM) {
            return Err(refused(422, format!("'{}' is a permission of the app's code already", key)));
        }
        perms.save_object(&key, &body.text("label")?, &body.text("category")?, &body.text("description")?, CUSTOM).map_err(|e| self.not_made(req, e))?;
        let saved = self.permission_objects().into_iter().find(|p| p.get("key").and_then(Json::as_str) == Some(key.as_str()));
        Ok(ok("permission", saved.unwrap_or(Json::Null)))
    }

    fn change_role(&self, req: &Request, perms: &Permissions, limits: &Option<Vec<String>>, id: i64, body: Option<&Fields>) -> Result<Response, Response> {
        let old = perms.roles().into_iter().find(|r| r.id == id);
        let had = old.as_ref().map(|r| r.permissions.clone()).unwrap_or_default();
        let Some(body) = body else {
            grantable(limits, &had)?;
            if old.is_some() {
                perms.delete_role(id).map_err(|e| self.not_made(req, e))?;
            }
            return Ok(ok("deleted", Json::Bool(old.is_some())));
        };
        let gives = body.texts("permissions")?;
        grantable(limits, &[gives.clone(), had].concat())?;
        let (name, slug, about) = (body.text("name")?, body.text("slug")?, body.text("description")?);
        if name.is_empty() {
            return Err(refused(422, "A role needs a name"));
        }
        let id = perms.save_role((id > 0).then_some(id), &name, &slug, &about, Some(gives)).map_err(|e| self.not_made(req, e))?;
        let groups = perms.user_groups();
        Ok(ok("role", perms.roles().iter().find(|r| r.id == id).map_or(Json::Null, |r| role_json(r, &groups))))
    }

    fn change_group(&self, req: &Request, perms: &Permissions, limits: &Option<Vec<String>>, id: i64, body: Option<&Fields>) -> Result<Response, Response> {
        let of = |ids: &[i64]| -> Vec<String> { perms.roles().iter().filter(|r| ids.contains(&r.id)).flat_map(|r| r.permissions.clone()).collect() };
        let old = perms.user_groups().into_iter().find(|g| g.id == id);
        let had = old.as_ref().map(|g| of(&g.role_ids)).unwrap_or_default();
        let Some(body) = body else {
            grantable(limits, &had)?;
            if old.is_some() {
                perms.delete_user_group(id).map_err(|e| self.not_made(req, e))?;
            }
            return Ok(ok("deleted", Json::Bool(old.is_some())));
        };
        let (roles, members, slug) = (body.rows("roleIds")?, body.texts("memberIds")?, body.text("slug")?);
        grantable(limits, &[of(&roles), had].concat())?;
        let (name, about) = (body.text("name")?, body.text("description")?);
        if name.is_empty() {
            return Err(refused(422, "A group needs a name"));
        }
        let id = perms.save_user_group((id > 0).then_some(id), &name, &slug, &about, Some(&roles), Some(&members)).map_err(|e| self.not_made(req, e))?;
        let all = perms.roles();
        Ok(ok("group", perms.user_groups().iter().find(|g| g.id == id).map_or(Json::Null, |g| group_json(g, &all))))
    }

    /// The accounts of the app, and every other user who is in a group or has a role.
    fn users(&self, perms: &Permissions) -> Result<Vec<Person>, String> {
        let people = self.people.read().held().clone();
        let mut users = people.list(200)?;
        let known: BTreeSet<String> = users.iter().map(|u| u.id.clone()).collect();
        users.extend(perms.known_users().into_iter().filter(|id| !known.contains(id)).map(|id| Person { name: id.clone(), id, ..Default::default() }));
        Ok(users)
    }

    /// Every permission that the app's code names, or somebody made here, with the places that ask for it.
    pub(super) fn permission_objects(&self) -> Vec<Json> {
        let sources = self.sources.read().held().clone();
        let mut of: BTreeMap<&str, Vec<Json>> = BTreeMap::new();
        for s in &sources {
            of.entry(s.key).or_default().push(Json::from_pairs([
                ("kind", Json::from(s.kind)), ("tag", Json::from(s.tag)), ("component", Json::from(s.component)), ("file", Json::from(s.file)), ("line", Json::from(s.line)),
            ]));
        }
        let mut objects: Vec<(String, String, Json)> = Vec::new();
        let mut add = |key: &str, label: &str, category: &str, about: &str, custom: bool, sources: Vec<Json>| {
            objects.push((category.to_lowercase(), key.to_lowercase(), Json::from_pairs([
                ("key", Json::from(key)), ("label", Json::from(label)), ("category", Json::from(category)), ("description", Json::from(about)), ("isCustom", Json::Bool(custom)),
                ("sources", Json::Array(sources)),
            ])));
        };
        for o in self.permissions.read().held().objects() {
            let custom = o.source_file == CUSTOM;
            let mut places = of.remove(o.key.as_str()).unwrap_or_default();
            if custom {
                places.push(Json::from_pairs([("kind", Json::from("custom")), ("tag", Json::from("Admin Custom"))]));
            } else if places.is_empty() {
                places.push(Json::from_pairs([("kind", Json::from("defined")), ("tag", Json::from("s.permissions.define()"))]));
            }
            add(&o.key, &o.label, &o.group, &o.description, custom, places);
        }
        for (key, places) in of {
            add(key, &humanize_key(key), &category_of(key), "", false, places);
        }
        objects.sort_by(|a, b| (&a.0, &a.1).cmp(&(&b.0, &b.1)));
        objects.into_iter().map(|o| o.2).collect()
    }

    fn rbac_state(&self, perms: &Permissions) -> Response {
        let (roles, groups) = (sorted(perms.roles(), |r| r.name.clone()), sorted(perms.user_groups(), |g| g.name.clone()));
        let users = match self.users(perms) {
            Ok(u) => u,
            Err(e) => return self.closed(true, &e),
        };
        let users = users.into_iter().map(|u| {
            let name = [&u.name, &u.email, &u.id].into_iter().find(|n| !n.is_empty()).cloned().unwrap_or_default();
            Json::from_pairs([("id", Json::from(u.id)), ("name", Json::from(name)), ("email", Json::from(u.email)), ("role", Json::from(u.role))])
        });
        Response::json(200, &Json::from_pairs([
            ("ok", Json::Bool(true)),
            // (without one, a change is gone when the app restarts, so the page offers none)
            ("dbAvailable", Json::Bool(perms.is_persistent())),
            ("permissions", Json::Array(self.permission_objects())),
            ("roles", Json::Array(roles.iter().map(|r| role_json(r, &groups)).collect())),
            ("groups", Json::Array(groups.iter().map(|g| group_json(g, &roles)).collect())),
            ("users", Json::Array(users.collect())),
        ]))
    }

    fn inspect(&self, perms: &Permissions, req: &Request) -> Response {
        let id = req.query_param("userId").unwrap_or("").trim();
        if id.is_empty() {
            return refused(400, "Specify userId");
        }
        let groups: Vec<UserGroup> = perms.user_groups().into_iter().filter(|g| g.members.iter().any(|m| m == id)).collect();
        let direct = perms.roles_of(id);
        let people = self.people.read().held().clone();
        let person = match people.look_up(id) {
            Err(e) => return self.closed(true, &e),
            Ok(Some(p)) => p,
            // (somebody the app doesn't list, who was given something)
            Ok(None) if !groups.is_empty() || !direct.is_empty() => Person { id: id.into(), ..Default::default() },
            Ok(None) => return refused(404, format!("No user has the id {}", id)),
        };
        let roles = sorted(perms.roles(), |r| r.name.clone()).into_iter().filter_map(|r| {
            let mut from: Vec<String> = groups.iter().filter(|g| g.role_ids.contains(&r.id)).map(|g| format!("group: {}", g.name)).collect();
            if direct.contains(&r.id) {
                from.push("direct assignment".into());
            }
            (!from.is_empty()).then(|| Json::from_pairs([
                ("id", Json::Int(r.id)), ("slug", Json::from(r.slug)), ("name", Json::from(r.name)), ("permissions", Json::from(sorted(r.permissions, String::clone))), ("sources", Json::from(from)),
            ]))
        });
        let mut out = Json::from_pairs([
            ("ok", Json::Bool(true)),
            ("user", person.to_json()),
            ("roles", Json::Array(roles.collect())),
            ("groups", Json::Array(groups.iter().map(|g| Json::from_pairs([("id", Json::Int(g.id)), ("slug", Json::from(g.slug.as_str())), ("name", Json::from(g.name.as_str()))])).collect())),
            ("permissions", Json::from(perms.effective_permissions(id))),
        ]);
        if let Some(key) = req.query_param("check").map(str::trim).filter(|c| !c.is_empty()) {
            out.insert("check", Json::from_pairs([("key", Json::from(key)), ("allowed", Json::Bool(perms.check(Some(id), key)))]));
        }
        Response::json(200, &out)
    }
}

/// Whether somebody with these permissions may hand out those (403 when not).
fn grantable(limits: &Option<Vec<String>>, gives: &[String]) -> Result<(), Response> {
    let Some(held) = limits else { return Ok(()) };
    match gives.iter().find(|p| !held.iter().any(|h| perm_matches(h, p))) {
        Some(p) => Err(refused(403, format!("This needs the '{}' permission, which your account doesn't have.", p))),
        None => Ok(()),
    }
}
