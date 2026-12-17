//! Access Control in the Admin Console: roles, user groups, Permission Objects, and what a user may do.

use super::AdminPanel;
use crate::auth::Permissions;
use crate::http::{Request, Response};
use crate::json::Json;

/// An account of the app, for the Console to show and to put in groups.
#[derive(Debug, Clone, Default)]
pub struct ConsoleUser {
    /// What `Setup::user` gives for this user
    pub id: String,
    pub name: String,
    pub email: String,
}

fn text<'a>(body: &'a Json, name: &str) -> Option<&'a str> {
    body.get(name).and_then(Json::as_str).map(str::trim)
}

fn texts(body: &Json, name: &str) -> Option<Vec<String>> {
    Some(body.get(name)?.as_array()?.iter().map(Json::to_string_value).filter(|s| !s.trim().is_empty()).collect())
}

fn ids(body: &Json, name: &str) -> Option<Vec<i64>> {
    Some(body.get(name)?.as_array()?.iter().filter_map(Json::as_i64).collect())
}

fn refused(status: u16, why: impl Into<String>) -> Response {
    Response::json(status, &Json::from_pairs([("ok", Json::Bool(false)), ("error", Json::from(why.into()))]))
}

impl AdminPanel {
    pub(super) fn api_rbac(&self, what: &str, req: &Request) -> Response {
        let perms = self.permissions.read().unwrap().clone();
        let body = if req.is_safe_method() { Json::Null } else { req.json().unwrap_or(Json::Null) };
        let done = match (what, req.method.as_str()) {
            ("rbac", "GET") => Ok(None),
            ("rbac/inspect", "GET") => return self.inspect(&perms, req),
            ("rbac/roles", "POST" | "PUT" | "PATCH") => save_role(&perms, &body).map(|id| Some(("role", "roles", id))),
            ("rbac/groups", "POST" | "PUT" | "PATCH") => save_group(&perms, &body).map(|id| Some(("group", "groups", id))),
            ("rbac/permissions", "POST") => {
                let key = text(&body, "key").unwrap_or("");
                if key.is_empty() || key.contains(char::is_whitespace) {
                    Err("A permission needs a key without spaces, like orders.refund".to_string())
                } else {
                    let category = text(&body, "category").or_else(|| text(&body, "group")).unwrap_or("");
                    perms.define(key, text(&body, "label").unwrap_or(""), category, text(&body, "description").unwrap_or(""), CUSTOM);
                    let saved = self.state(&perms);
                    let one = saved["permissions"].as_array().and_then(|l| l.iter().find(|p| p["key"].as_str() == Some(key))).cloned();
                    return Response::json(200, &with(saved, "permission", one));
                }
            }
            ("rbac/roles", "DELETE") => perms.delete_role(body["id"].as_i64().unwrap_or(0)).map(|_| None),
            ("rbac/groups", "DELETE") => perms.delete_user_group(body["id"].as_i64().unwrap_or(0)).map(|_| None),
            ("rbac/permissions", "DELETE") => perms.undefine(text(&body, "key").unwrap_or(""), CUSTOM).map(|_| None),
            _ => return refused(405, "Method Not Allowed"),
        };
        match done {
            Err(e) => refused(400, e),
            Ok(saved) => {
                let state = self.state(&perms);
                let Some((name, list, id)) = saved else { return Response::json(200, &state) };
                let one = state[list].as_array().and_then(|l| l.iter().find(|x| x["id"].as_i64() == Some(id))).cloned();
                Response::json(200, &with(state, name, one))
            }
        }
    }

    /// The accounts of the app that its setup lists, and every other user who is in a group or has a role.
    fn users(&self, perms: &Permissions) -> Vec<ConsoleUser> {
        let f = self.own.read().unwrap().users.clone();
        let mut users = f.map_or(Vec::new(), |f| f());
        if let Some(a) = self.auth.read().unwrap().as_ref() {
            users.extend(a.list_users().into_iter().map(|u| ConsoleUser { id: u.id, name: u.name, email: u.email }));
        }
        for id in perms.known_users() {
            users.push(ConsoleUser { name: id.clone(), id, email: String::new() });
        }
        let mut seen = std::collections::BTreeSet::new();
        users.retain(|u| seen.insert(u.id.clone()));
        users
    }

    fn state(&self, perms: &Permissions) -> Json {
        let mut all = perms.snapshot_json();
        let roles = all["roles"].as_array().unwrap_or_default().to_vec();
        let groups = all["groups"].as_array().unwrap_or_default().to_vec();
        let role_ids = |g: &Json| -> Vec<i64> { g["roleIds"].as_array().unwrap_or_default().iter().filter_map(Json::as_i64).collect() };
        let permissions = all["permissions"].as_array().unwrap_or_default().iter().map(|p| {
            let source = p["source"].as_str().unwrap_or("");
            let custom = source == CUSTOM;
            Json::from_pairs([
                ("key", p["key"].clone()),
                ("label", p["label"].clone()),
                ("category", p["group"].clone()),
                ("description", p["description"].clone()),
                ("isCustom", Json::Bool(custom)),
                ("sources", Json::Array(if custom || source.is_empty() { vec![] } else { vec![Json::from_pairs([("file", Json::from(source))])] })),
            ])
        });
        let permissions = Json::Array(permissions.collect());
        let full_roles = roles.iter().map(|r| {
            let mut r = r.clone();
            let id = r["id"].as_i64().unwrap_or(0);
            r.insert("permissionCount", Json::from(r["permissions"].as_array().map_or(0, <[Json]>::len)));
            r.insert("groupCount", Json::from(groups.iter().filter(|g| role_ids(g).contains(&id)).count()));
            r
        });
        let full_roles = Json::Array(full_roles.collect());
        let full_groups = groups.iter().map(|g| {
            let mut g = g.clone();
            let mine: Vec<&Json> = roles.iter().filter(|r| r["id"].as_i64().is_some_and(|id| role_ids(&g).contains(&id))).collect();
            let mut keys: Vec<String> = mine.iter().flat_map(|r| r["permissions"].as_array().unwrap_or_default()).map(Json::to_string_value).collect();
            keys.sort();
            keys.dedup();
            g.insert("memberIds", g["members"].clone());
            g.insert("memberCount", Json::from(g["members"].as_array().map_or(0, <[Json]>::len)));
            g.insert("roles", Json::Array(mine.iter().map(|r| Json::from_pairs([("id", r["id"].clone()), ("name", r["name"].clone())])).collect()));
            g.insert("effectivePermissions", Json::from(keys));
            g
        });
        let full_groups = Json::Array(full_groups.collect());
        let users = self.users(perms).into_iter().map(|u| Json::from_pairs([("id", Json::from(u.id)), ("name", Json::from(u.name)), ("email", Json::from(u.email))]));
        all.insert("ok", Json::Bool(true));
        all.insert("persistent", Json::Bool(perms.is_persistent()));
        all.insert("permissions", permissions);
        all.insert("roles", full_roles);
        all.insert("groups", full_groups);
        all.insert("users", Json::Array(users.collect()));
        all
    }

    fn inspect(&self, perms: &Permissions, req: &Request) -> Response {
        let user = req.query_param("userId").or_else(|| req.query_param("user")).unwrap_or("").trim();
        if user.is_empty() {
            return refused(400, "Say which user: ?userId=7");
        }
        let snap = perms.snapshot_json();
        let groups: Vec<&Json> = snap["groups"].as_array().unwrap_or_default().iter().filter(|g| g["members"].as_array().is_some_and(|m| m.iter().any(|x| x.as_str() == Some(user)))).collect();
        let direct = perms.roles_of(user);
        let roles = snap["roles"].as_array().unwrap_or_default().iter().filter_map(|r| {
            let id = r["id"].as_i64()?;
            let mut from: Vec<String> = groups.iter().filter(|g| g["roleIds"].as_array().is_some_and(|l| l.iter().any(|x| x.as_i64() == Some(id)))).map(|g| format!("group {}", g["name"].to_string_value())).collect();
            if direct.contains(&id) {
                from.insert(0, "directly".into());
            }
            let mut r = r.clone();
            r.insert("sources", Json::from(from.clone()));
            (!from.is_empty()).then_some(r)
        });
        let mut out = Json::from_pairs([
            ("ok", Json::Bool(true)),
            ("user", Json::from_pairs([("id", Json::from(user))])),
            ("roles", Json::Array(roles.collect())),
            ("groups", Json::Array(groups.iter().map(|g| Json::from_pairs([("id", g["id"].clone()), ("name", g["name"].clone())])).collect())),
            ("permissions", Json::from(perms.effective_permissions(user))),
        ]);
        if let Some(key) = req.query_param("check").map(str::trim).filter(|c| !c.is_empty()) {
            out.insert("check", Json::from_pairs([("key", Json::from(key)), ("allowed", Json::Bool(perms.check(Some(user), key)))]));
        }
        Response::json(200, &out)
    }
}

/// Where a Permission Object comes from that was made in the Console.
const CUSTOM: &str = "admin";

fn with(mut all: Json, name: &str, one: Option<Json>) -> Json {
    all.insert(name, one.unwrap_or(Json::Null));
    all
}

/// A new role, or with an `id` what changes of one.
fn save_role(perms: &Permissions, body: &Json) -> Result<i64, String> {
    let id = match body.get("id").and_then(Json::as_i64) {
        Some(id) => {
            perms.update_role(id, text(body, "name"), text(body, "slug"), text(body, "description"))?;
            id
        }
        None => {
            let name = text(body, "name").filter(|n| !n.is_empty()).ok_or("A role needs a name")?;
            perms.create_role(name, text(body, "slug").unwrap_or(""), text(body, "description").unwrap_or(""))?.id
        }
    };
    if let Some(keys) = texts(body, "permissions") {
        perms.set_role_permissions(id, keys)?;
    }
    Ok(id)
}

/// A new group, or with an `id` what changes of one: its name, all its roles, all its members, or one of them.
fn save_group(perms: &Permissions, body: &Json) -> Result<i64, String> {
    if let Some(action) = text(body, "action") {
        let id = body.get("groupId").or_else(|| body.get("id")).and_then(Json::as_i64).unwrap_or(0);
        let user = body["userId"].to_string_value();
        match action {
            "addMember" | "removeMember" if user.trim().is_empty() => return Err("Say which user: userId".into()),
            "addMember" => perms.add_user_to_group(id, user.trim())?,
            "removeMember" => perms.remove_user_from_group(id, user.trim())?,
            "assignRole" => perms.assign_role_to_group(id, body["roleId"].as_i64().unwrap_or(0))?,
            _ => return Err(format!("There is no action {:?}", action)),
        }
        return Ok(id);
    }
    let id = match body.get("id").and_then(Json::as_i64) {
        Some(id) => {
            perms.update_user_group(id, text(body, "name"), text(body, "description"))?;
            id
        }
        None => {
            let name = text(body, "name").filter(|n| !n.is_empty()).ok_or("A group needs a name")?;
            perms.create_user_group(name, text(body, "slug").unwrap_or(""), text(body, "description").unwrap_or(""))?.id
        }
    };
    if let Some(roles) = ids(body, "roleIds") {
        perms.set_group_roles(id, &roles)?;
    }
    if let Some(members) = texts(body, "memberIds") {
        perms.set_group_members(id, &members)?;
    }
    Ok(id)
}
