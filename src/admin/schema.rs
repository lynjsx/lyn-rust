//! What the Admin Console shows, `GET api/schema`, and runs, `POST api/invoke`.

use std::collections::BTreeMap;
use std::sync::Arc;
use std::time::Instant;

use super::{humanize, only, refused, slug, AdminItem, AdminPanel};
use crate::compiler::source_file;
use crate::dev::port;
use crate::http::fields::Fields;
use crate::http::request::Request;
use crate::http::response::Response;
use crate::http::rpc::RpcError;
use crate::json::Json;
use crate::sync::Held;

/// What a function of the Console gives: a value, or the answer of an endpoint.
pub enum AdminAnswer {
    Value(Json),
    Response(Response),
}

pub type AdminCallFn = Arc<dyn Fn(&Request, &Json) -> Result<AdminAnswer, RpcError> + Send + Sync>;

/// What is known of an item beside what `AdminItem` says.
#[derive(Clone, Default)]
pub struct ItemMore {
    /// "attribute" (`#[admin]`), "convention" (its address, name or folder), or "" for one that code registered
    pub found: &'static str,
    /// As the app writes them: `#[auth("admin")]`
    pub attributes: Vec<String>,
    /// The parts of its address
    pub in_path: Vec<String>,
    pub upload: bool,
    pub group_order: Option<i32>,
    /// The ability that the function itself asks for, for the Console to show
    pub asks: Option<String>,
    /// Runs it, instead of `AdminItem::handler`: with the status and the data of an error
    pub call: Option<AdminCallFn>,
}

/// A parameter of an item, as a field of its form: `AdminParam { name: "tag", ..AdminParam::NEW }`.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct AdminParam {
    pub name: &'static str,
    /// How the page sends it: `int`, `float`, `bool`, `string`, `array`, or `mixed` for other JSON
    pub value: &'static str,
    /// The input: `text`, `number`, `checkbox`, `select`, `textarea`, `json`, `file`...
    pub input: &'static str,
    /// `path`, `query`, `body` or `file` of an endpoint, and `arg` of a function
    pub source: &'static str,
    /// The choices of a `select`, and what they are called when their values don't say it
    pub options: &'static [&'static str],
    pub labels: &'static [&'static str],
    pub required: bool,
    /// Whether it may be left out
    pub nullable: bool,
    /// Gets the file of an import: its text, or its rows
    pub csv: bool,
    pub label: Option<&'static str>,
    pub placeholder: Option<&'static str>,
    pub help: Option<&'static str>,
    pub default: Option<&'static str>,
    pub min: Option<&'static str>,
    pub max: Option<&'static str>,
    pub step: Option<&'static str>,
    pub rows: u32,
}

impl AdminParam {
    /// A text that must be given.
    pub const NEW: AdminParam = AdminParam {
        name: "", value: "string", input: "text", source: "arg", options: &[], labels: &[], required: true, nullable: false, csv: false, label: None, placeholder: None, help: None, default: None,
        min: None, max: None, step: None, rows: 3,
    };

    /// The name that the page sends it by: the page knows the text of a CSV file as `csv`.
    fn sent_as(&self) -> &'static str {
        if self.csv && self.value == "string" && !matches!(self.name, "csv" | "rows") { "csv" } else { self.name }
    }

    fn to_json(self) -> Json {
        let text = |t: Option<&str>| Json::from(t.unwrap_or(""));
        let number = |t: Option<&str>| t.map_or(Json::Null, |t| match Json::parse(t) {
            Ok(n @ (Json::Int(_) | Json::Float(_))) => n.for_a_page(),
            _ => Json::from(t),
        });
        let default = self.default.map_or(Json::Null, |d| match self.value {
            "string" => Json::from(d),
            _ => Json::parse(d).unwrap_or_else(|_| Json::from(d)),
        });
        let options = self.options.iter().enumerate().map(|(i, o)| {
            let label = self.labels.get(i).filter(|l| !l.is_empty()).map_or_else(|| humanize(o), |l| l.to_string());
            Json::from_pairs([("value", Json::from(*o)), ("label", Json::from(label))])
        });
        Json::from_pairs([
            ("name", Json::from(self.sent_as())),
            ("label", Json::from(self.label.map_or_else(|| humanize(self.name), str::to_string))),
            ("valueType", Json::from(self.value)),
            ("input", Json::from(self.input)),
            ("source", Json::from(self.source)),
            ("required", Json::Bool(self.required)),
            ("nullable", Json::Bool(self.nullable)),
            ("default", default.for_a_page()),
            ("placeholder", text(self.placeholder)),
            ("help", text(self.help)),
            ("options", Json::Array(options.collect())),
            ("min", number(self.min)),
            ("max", number(self.max)),
            ("step", self.step.map_or(match self.value {
                "int" => Json::from("1"),
                "float" => Json::from("any"),
                _ => Json::Null,
            }, Json::from)),
            ("rows", Json::from(self.rows as i64)),
        ])
    }
}

/// The id that the page knows an item by.
fn full_id(i: &AdminItem, more: &ItemMore) -> String {
    match i.kind.as_str() {
        _ if more.found.is_empty() => format!("registered:{}", i.id),
        "endpoint" => format!("endpoint:{}:{}", i.method, i.path.as_deref().unwrap_or("")),
        k => format!("{}:{}", k, i.id),
    }
}

impl AdminPanel {
    fn may_use(&self, req: &Request, i: &AdminItem) -> bool {
        i.ability.as_ref().is_none_or(|a| self.has(req, a)) // (H-13: nobody has it when nobody says who does)
    }

    pub(super) fn api_schema(&self, req: &Request) -> Response {
        if req.method != "GET" {
            return only("GET");
        }
        let params = self.params.read().held().clone();
        // (without a rule about who may use the Console, everything is shown, and `invoke` says what somebody lacks)
        let some = self.has_guard() || self.ability().is_some();
        let mut items: Vec<(AdminItem, ItemMore, String)> = self.shown().into_iter().filter(|(i, _)| !some || self.may_use(req, i)).map(|(i, m)| { let id = full_id(&i, &m); (i, m, id) }).collect();
        for (i, _, _) in &mut items {
            if i.title.trim().is_empty() {
                i.title = humanize(&i.id);
            }
        }
        items.sort_by_cached_key(|(i, _, id)| (i.order, i.title.to_lowercase(), id.clone()));

        let metas = self.groups.read().held().clone();
        let meta = |name: &str| metas.iter().find(|m| m.name.eq_ignore_ascii_case(name));
        let mut by_type: BTreeMap<&str, i64> = BTreeMap::new();
        // The name, the order, how many, and how many of each type
        let mut groups: Vec<(String, i32, i64, BTreeMap<&str, i64>)> = Vec::new();
        for (i, more, _) in &items {
            let kind = i.panel_type.as_str();
            *by_type.entry(kind).or_default() += 1;
            let at = groups.iter().position(|g| g.0.eq_ignore_ascii_case(&i.group)).unwrap_or_else(|| {
                let m = meta(&i.group);
                groups.push((m.map_or(i.group.clone(), |m| m.name.clone()), m.map_or(more.group_order.unwrap_or(i.order), |m| m.order), 0, BTreeMap::new()));
                groups.len() - 1
            });
            let g = &mut groups[at];
            if let (None, Some(o)) = (meta(&i.group), more.group_order) {
                g.1 = g.1.min(o);
            }
            g.2 += 1;
            *g.3.entry(kind).or_default() += 1;
        }
        groups.sort_by_cached_key(|g| (g.1, g.0.to_lowercase()));
        // (a tab's address is its own: names such as `R&D` and `R D` would share one, and the first three are the page's)
        let mut slugs: Vec<String> = ["overview", "rbac", "docs"].map(String::from).to_vec();
        for (name, ..) in &groups {
            let first = slug(name);
            let free = std::iter::once(first.clone()).chain((2..).map(|n| format!("{}-{}", first, n))).find(|s| !slugs.contains(s));
            slugs.extend(free);
        }
        let slugs: Vec<(String, String)> = groups.iter().map(|g| g.0.clone()).zip(slugs.split_off(3)).collect();
        let slug_of = |group: &str| slugs.iter().find(|s| s.0.eq_ignore_ascii_case(group)).map_or("", |s| s.1.as_str());
        let of_kind = |k: &str| items.iter().filter(|(i, _, _)| i.kind == k).count();
        let (endpoints, rpcs) = (of_kind("endpoint"), of_kind("rpc"));
        let counts = Json::from_pairs([
            ("total", Json::from(items.len())),
            ("groups", Json::from(groups.len())),
            ("endpoints", Json::from(endpoints)),
            ("rpcs", Json::from(rpcs)),
            ("adminRpcs", Json::from(items.len() - endpoints - rpcs)),
            ("byType", Json::from_pairs(by_type.into_iter().map(|(k, n)| (k, Json::Int(n))))),
        ]);
        let list = items.iter().map(|(i, more, id)| self.item_json(i, more, id, slug_of(&i.group), params.get(&i.id).map_or(&[], Vec::as_slice)));
        let list = Json::Array(list.collect());
        let groups = groups.iter().map(|(name, order, count, types)| {
            let m = meta(name);
            Json::from_pairs([
                ("slug", Json::from(slug_of(name))),
                ("icon", Json::from(m.map_or("", |m| m.icon.as_str()))),
                ("order", Json::from(*order)),
                ("description", Json::from(m.map_or("", |m| m.description.as_str()))),
                ("count", Json::Int(*count)),
                ("types", Json::from_pairs(types.iter().map(|(k, n)| (*k, Json::Int(*n))))),
                ("name", Json::from(name.as_str())),
            ])
        });
        let groups = Json::Array(groups.collect());
        let session = self.let_in(req);
        let (roles, _, user_groups) = self.permissions.read().held().summary();
        Response::json(200, &Json::from_pairs([
            ("ok", Json::Bool(true)),
            ("title", Json::from(self.opts.title.as_str())),
            ("prefix", Json::from(self.opts.prefix.as_str())),
            ("framework", port::framework(self.own.read().held().extension.unwrap_or(source_file::EXTENSIONS[0]))),
            ("features", port::features(&port::ADMIN_FEATURES)),
            ("text", port::admin_text()),
            ("rpcPath", Json::from("/_lyn/rpc")),
            ("studioUrl", Json::from(self.studio_url())),
            ("mode", Json::from(if self.guarded() || self.opts.production { "guarded" } else { "dev-loopback" })),
            ("loggedIn", Json::Bool(session.is_some())),
            ("loginAvailable", Json::Bool(self.can_sign_in())),
            ("user", session.map_or(Json::Null, |s| s.to_json())),
            ("rbacSummary", Json::from_pairs([("permissions", Json::from(self.permission_objects().len())), ("roles", Json::from(roles)), ("groups", Json::from(user_groups))])),
            ("counts", counts),
            ("groups", groups),
            ("items", list),
        ]))
    }

    fn item_json(&self, i: &AdminItem, more: &ItemMore, id: &str, group: &str, fields: &[AdminParam]) -> Json {
        let kind = i.panel_type.as_str();
        // What only reads is asked when the Console shows it; nothing that changes something ever is
        let reads = matches!(kind, "table" | "stats" | "chart" | "log" | "detail");
        let auto = i.auto_load && reads && !fields.iter().any(|f| f.required && f.default.is_none_or(str::is_empty));
        let submit = match (i.submit_label.trim(), kind) {
            (l, _) if !l.is_empty() => l,
            (_, "table" | "log") => "Load",
            (_, "stats" | "chart" | "detail") => "Fetch",
            (_, "form") => "Submit",
            (_, "action") => "Run Action",
            (_, "import") => "Import CSV",
            _ => "Execute",
        };
        let strings = |l: &[String]| Json::from(l.to_vec());
        Json::from_pairs([
            ("id", Json::from(id)),
            ("kind", Json::from(i.kind.as_str())),
            ("group", Json::from(i.group.as_str())),
            ("groupSlug", Json::from(group)),
            ("groupOrder", more.group_order.map_or(Json::Null, Json::from)),
            ("type", Json::from(kind)),
            ("title", Json::from(i.title.trim())),
            ("description", Json::from(i.description.trim())),
            ("icon", Json::from(i.icon.as_str())),
            ("order", Json::from(i.order)),
            ("ability", Json::from(i.ability.clone().or_else(|| more.asks.clone()))),
            ("method", Json::from(i.method.as_str())),
            ("path", Json::from(i.path.clone())),
            ("fn", Json::from(i.fn_name.as_str())),
            ("placeholders", strings(&more.in_path)),
            ("hasUpload", Json::Bool(more.upload)),
            ("params", Json::Array(fields.iter().map(|f| f.to_json()).collect())),
            ("columns", strings(&i.columns)),
            ("attributes", strings(&more.attributes)),
            ("source", Json::from(i.source.as_str())),
            ("confirm", Json::from(i.confirm.clone())),
            ("danger", Json::Bool(i.danger)),
            ("autoLoad", Json::Bool(auto)),
            ("submitLabel", Json::from(submit)),
            ("discovery", Json::from(if more.found.is_empty() { "registered" } else { more.found })),
        ])
    }

    pub(super) fn api_invoke(&self, req: &Request) -> Response {
        if req.method != "POST" {
            return only("POST");
        }
        let read = Fields::of(req).and_then(|f| Ok((f.text("id")?, f.object("args")?)));
        let (id, mut args) = match read {
            Ok(r) => r,
            Err(e) => return e.into(),
        };
        let id = id.as_str();
        if id.is_empty() {
            return refused(400, "Specify an admin item id");
        }
        // (by the name of its function too, for a program that calls it)
        let items = self.shown();
        let found = items.iter().find(|(i, m)| full_id(i, m) == id).or_else(|| items.iter().find(|(i, _)| i.id == id || i.fn_name == id));
        let Some((item, more)) = found else {
            return refused(404, format!("Unknown admin action '{}'", id));
        };
        if !self.may_use(req, item) {
            return refused(403, "Forbidden");
        }
        for p in self.params.read().held().get(&item.id).into_iter().flatten().filter(|p| p.sent_as() != p.name) {
            if let (None, Some(v)) = (args.get(p.name), args.get(p.sent_as()).cloned()) {
                args.insert(p.name, v);
            }
        }
        let start = Instant::now();
        let done = match &more.call {
            Some(f) => f(req, &args),
            None => (item.handler)(req, &args).map(AdminAnswer::Value).map_err(|e| RpcError::new(422, e)),
        };
        let took = ("durationMs", Json::Float((start.elapsed().as_secs_f64() * 100_000.0).round() / 100.0));
        match done {
            Ok(AdminAnswer::Value(v)) => Response::json(200, &Json::from_pairs([("ok", Json::Bool(true)), ("status", Json::Int(200)), ("result", v.for_a_page()), took])),
            Ok(AdminAnswer::Response(r)) => {
                let text = String::from_utf8_lossy(&r.body).into_owned();
                let value = Json::parse(&text).unwrap_or_else(|_| Json::from(text));
                let error = value.get("error").cloned().filter(|_| r.status >= 400);
                let mut out = Json::from_pairs([("ok", Json::Bool(r.status < 400)), ("status", Json::from(r.status as i64)), ("result", value.for_a_page()), took]);
                if let Some(e) = error {
                    out.insert("error", e);
                }
                Response::json(if r.status >= 400 { r.status } else { 200 }, &out)
            }
            Err(e) => {
                let shown = if e.user_facing { e.message } else if self.may_tell(req) { crate::dev::mask::message(&e.message) } else { "Internal Server Error".into() };
                let mut out = Json::from_pairs([("ok", Json::Bool(false)), ("status", Json::from(e.status as i64)), ("error", Json::from(shown)), took]);
                match e.data {
                    // What is wrong with each field, as a list
                    Some(Json::Object(fields)) if e.status == 422 => {
                        out.insert("errors", Json::from_pairs(fields.into_iter().map(|(k, v)| (k, if v.as_array().is_some() { v } else { Json::Array(vec![v]) }))));
                    }
                    Some(d) => out.insert("data", d.for_a_page()),
                    None => {}
                }
                Response::json(e.status, &out)
            }
        }
    }
}
