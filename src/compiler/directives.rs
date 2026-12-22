//! Parser for Lyn-Rust attributes and doc-comment directives attached to functions.
//! Supports BOTH idiomatic Rust attributes AND `//lyn:` / `/// @` directives:
//!   - `#[route("/path/{param}")]` / `#[route("POST", "/api/items")]` / `//lyn:route [METHOD] /path`
//!   - `#[auth]` / `#[auth("ability", redirect = "/login")]` / `//lyn:auth ...`
//!   - `#[permission("tasks.create", label = "Create", group = "Tasks")]` / `//lyn:permission ...`
//!   - `#[admin(group = "Orders", kind = "table", title = "...", order = 10, ...)]` / `//lyn:admin ...`
//!   - `#[rate_limit(max = 60, decay = 60, key = "api")]` / `//lyn:ratelimit 60 60`
//!   - `#[middleware("AuditMw")]` / `//lyn:middleware AuditMw`
//!   - `#[service("billing")]` / `//lyn:service billing`

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum AdminPanelType {
    Stats,
    Table,
    Chart,
    Log,
    Detail,
    Form,
    ImportCsv,
    Action,
    Custom,
}

impl AdminPanelType {
    pub fn as_str(&self) -> &'static str {
        match self {
            AdminPanelType::Stats => "stats",
            AdminPanelType::Table => "table",
            AdminPanelType::Chart => "chart",
            AdminPanelType::Log => "log",
            AdminPanelType::Detail => "detail",
            AdminPanelType::Form => "form",
            AdminPanelType::ImportCsv => "import",
            AdminPanelType::Action => "action",
            AdminPanelType::Custom => "custom",
        }
    }

    pub fn from_str(s: &str) -> Self {
        match s.trim().to_ascii_lowercase().as_str() {
            "stats" => AdminPanelType::Stats,
            "table" => AdminPanelType::Table,
            "chart" => AdminPanelType::Chart,
            "log" => AdminPanelType::Log,
            "detail" => AdminPanelType::Detail,
            "form" => AdminPanelType::Form,
            "import" | "csv" | "import_csv" => AdminPanelType::ImportCsv,
            "action" => AdminPanelType::Action,
            "custom" => AdminPanelType::Custom,
            _ => AdminPanelType::Table,
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RouteDirective {
    pub method: String,
    pub path: String,
}

#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct AuthDirective {
    pub ability: Option<String>,
    pub redirect: Option<String>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PermissionDirective {
    pub key: String,
    pub label: Option<String>,
    pub group: Option<String>,
    pub description: Option<String>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct AdminDirective {
    pub group: String,
    pub panel_type: Option<AdminPanelType>,
    pub title: Option<String>,
    pub description: Option<String>,
    pub icon: Option<String>,
    pub order: i32,
    pub columns: Option<String>,
    pub confirm: Option<String>,
    pub danger: bool,
    pub hidden: bool,
    pub ability: Option<String>,
    pub submit_label: Option<String>,
    pub auto_load: Option<bool>,
    /// Where its tab stands, when no `register_group` says so
    pub group_order: Option<i32>,
}

/// `#[field("role", label = "Role", options = "admin: Administrator, member")]`: what a field of the Admin Console's form
/// is, when the parameter's name and type don't say it.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct FieldDirective {
    pub name: String,
    pub input: Option<String>,
    pub label: Option<String>,
    /// Each with its label
    pub options: Vec<(String, String)>,
    pub placeholder: Option<String>,
    pub help: Option<String>,
    pub default: Option<String>,
    pub required: Option<bool>,
    pub min: Option<String>,
    pub max: Option<String>,
    pub step: Option<String>,
    pub rows: Option<u32>,
}

impl Default for AdminDirective {
    fn default() -> Self {
        Self {
            group: "General".to_string(),
            panel_type: None,
            title: None,
            description: None,
            icon: None,
            order: 100,
            columns: None,
            confirm: None,
            danger: false,
            hidden: false,
            ability: None,
            submit_label: None,
            auto_load: None,
            group_order: None,
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RateLimitDirective {
    pub max: u32,
    pub decay_seconds: u32,
    pub key: Option<String>,
}

impl Default for RateLimitDirective {
    fn default() -> Self {
        Self {
            max: 60,
            decay_seconds: 60,
            key: None,
        }
    }
}

#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct FunctionDirectives {
    pub route: Option<RouteDirective>,
    pub auth: Option<AuthDirective>,
    pub permissions: Vec<PermissionDirective>,
    pub admin: Option<AdminDirective>,
    pub fields: Vec<FieldDirective>,
    pub rate_limit: Option<RateLimitDirective>,
    pub middlewares: Vec<String>,
    pub service: Option<String>,
    pub doc_summary: Option<String>,
}

/// Parses preceding `#[...]` Rust attributes and `//lyn:` / `/// @` comment lines.
pub fn parse_leading_block(lines: &[&str]) -> FunctionDirectives {
    let mut out = FunctionDirectives::default();
    for raw in lines {
        let line = raw.trim();
        if let Some(rest) = line.strip_prefix("//lyn:") {
            parse_directive_line(&mut out, rest.trim());
        } else if let Some(inner) = line.strip_prefix("///") {
            let trimmed = inner.trim();
            if let Some(at) = trimmed.strip_prefix('@') {
                parse_directive_line(&mut out, at.trim());
            } else if !trimmed.is_empty() && out.doc_summary.is_none() {
                out.doc_summary = Some(trimmed.to_string());
            }
        } else if line.starts_with("#[") && line.ends_with(']') {
            let inner = line[2..line.len() - 1].trim();
            // Strip optional `lyn::` prefix, e.g. `#[lyn::route("/")]`
            let inner = inner.strip_prefix("lyn::").unwrap_or(inner);
            parse_directive_line(&mut out, inner);
        }
    }
    out
}

fn parse_directive_line(out: &mut FunctionDirectives, rest: &str) {
    if rest.is_empty() {
        return;
    }
    let split_idx = rest.find(|c: char| c.is_ascii_whitespace() || c == '(');
    let (kind, raw_args) = match split_idx {
        Some(idx) => {
            let mut args = rest[idx..].trim();
            if args.starts_with('(') && args.ends_with(')') {
                args = &args[1..args.len() - 1];
            }
            (&rest[..idx], args.trim())
        }
        None => (rest, ""),
    };

    let tokens = parse_kv_tokens(raw_args);
    match kind.to_ascii_lowercase().as_str() {
        "route" => {
            let mut method: Option<String> = None;
            let mut path: Option<String> = None;
            for (k, v) in tokens {
                match k.as_deref().map(str::to_ascii_lowercase).as_deref() {
                    Some("method") => method = Some(v.to_ascii_uppercase()),
                    Some("path") => path = Some(v),
                    None => {
                        if path.is_none() && method.is_none() {
                            if is_http_method(&v) {
                                method = Some(v.to_ascii_uppercase());
                            } else {
                                path = Some(v);
                            }
                        } else if path.is_none() {
                            path = Some(v);
                        }
                    }
                    _ => {}
                }
            }
            if let Some(p) = path {
                out.route = Some(RouteDirective {
                    method: method.unwrap_or_else(|| "GET".to_string()),
                    path: p,
                });
            }
        }
        "auth" => {
            let mut auth = AuthDirective::default();
            for (k, v) in tokens {
                match k.as_deref().map(str::to_ascii_lowercase).as_deref() {
                    Some("redirect") => auth.redirect = Some(v),
                    Some("ability") => auth.ability = Some(v),
                    None if auth.ability.is_none() => auth.ability = Some(v),
                    _ => {}
                }
            }
            out.auth = Some(auth);
        }
        "permission" => {
            let mut key = None;
            let mut label = None;
            let mut group = None;
            let mut description = None;
            for (k, v) in tokens {
                match k.as_deref().map(str::to_ascii_lowercase).as_deref() {
                    Some("key") => key = Some(v),
                    Some("label") => label = Some(v),
                    Some("group") | Some("category") => group = Some(v),
                    Some("description") => description = Some(v),
                    None if key.is_none() => key = Some(v),
                    _ => {}
                }
            }
            if let Some(k) = key {
                out.permissions.push(PermissionDirective {
                    key: k,
                    label,
                    group,
                    description,
                });
            }
        }
        "admin" => {
            let mut adm = out.admin.take().unwrap_or_default();
            for (k, v) in tokens {
                match k.as_deref().map(str::to_ascii_lowercase).as_deref() {
                    Some("group") => adm.group = v,
                    Some("type") | Some("kind") => adm.panel_type = Some(AdminPanelType::from_str(&v)),
                    Some("title") => adm.title = Some(v),
                    Some("description") => adm.description = Some(v),
                    Some("icon") => adm.icon = Some(v),
                    Some("order") => adm.order = v.parse().unwrap_or(100),
                    Some("group_order") | Some("grouporder") => adm.group_order = v.parse().ok(),
                    Some("columns") => adm.columns = Some(v),
                    Some("confirm") => adm.confirm = Some(v),
                    Some("danger") => adm.danger = matches!(v.to_ascii_lowercase().as_str(), "true" | "1"),
                    Some("hidden") => adm.hidden = matches!(v.to_ascii_lowercase().as_str(), "true" | "1"),
                    Some("ability") => adm.ability = Some(v),
                    Some("submitlabel") | Some("submit_label") => adm.submit_label = Some(v),
                    Some("autoload") | Some("auto_load") => {
                        adm.auto_load = Some(matches!(v.to_ascii_lowercase().as_str(), "true" | "1"));
                    }
                    _ => {}
                }
            }
            out.admin = Some(adm);
        }
        "field" => {
            let mut f = FieldDirective::default();
            for (k, v) in tokens {
                match k.as_deref().map(str::to_ascii_lowercase).as_deref() {
                    None | Some("name") => f.name = v,
                    Some("input") | Some("type") => f.input = Some(v),
                    Some("label") => f.label = Some(v),
                    Some("options") => {
                        f.options = v.split(',').map(str::trim).filter(|o| !o.is_empty()).map(|o| o.split_once(':').map_or((o.to_string(), o.to_string()), |(v, l)| (v.trim().to_string(), l.trim().to_string()))).collect();
                    }
                    Some("placeholder") => f.placeholder = Some(v),
                    Some("help") => f.help = Some(v),
                    Some("default") => f.default = Some(v),
                    Some("required") => f.required = Some(matches!(v.to_ascii_lowercase().as_str(), "true" | "1")),
                    Some("min") => f.min = Some(v),
                    Some("max") => f.max = Some(v),
                    Some("step") => f.step = Some(v),
                    Some("rows") => f.rows = v.parse().ok(),
                    _ => {}
                }
            }
            out.fields.push(f);
        }
        "ratelimit" | "rate_limit" => {
            let mut rl = RateLimitDirective::default();
            let mut pos = 0usize;
            for (k, v) in tokens {
                match k.as_deref().map(str::to_ascii_lowercase).as_deref() {
                    Some("max") => rl.max = v.parse().unwrap_or(60),
                    Some("decay") | Some("decay_seconds") | Some("decayseconds") => {
                        rl.decay_seconds = v.parse().unwrap_or(60);
                    }
                    Some("key") | Some("by") => rl.key = Some(v),
                    None => {
                        if pos == 0 {
                            rl.max = v.parse().unwrap_or(60);
                        } else if pos == 1 {
                            rl.decay_seconds = v.parse().unwrap_or(60);
                        } else {
                            rl.key = Some(v);
                        }
                        pos += 1;
                    }
                    _ => {}
                }
            }
            out.rate_limit = Some(rl);
        }
        "middleware" => {
            for (_, v) in tokens {
                for name in v.split(',').map(str::trim).filter(|s| !s.is_empty()) {
                    out.middlewares.push(name.to_string());
                }
            }
        }
        "service" => {
            for (k, v) in tokens {
                if k.is_none() || k.as_deref() == Some("name") {
                    out.service = Some(v);
                    break;
                }
            }
        }
        _ => {}
    }
}

fn is_http_method(s: &str) -> bool {
    matches!(
        s.to_ascii_uppercase().as_str(),
        "GET" | "POST" | "PUT" | "PATCH" | "DELETE" | "HEAD" | "OPTIONS" | "ANY"
    )
}

/// Parses whitespace/comma-separated positional or `key = "val"` / `key=val` tokens.
fn parse_kv_tokens(input: &str) -> Vec<(Option<String>, String)> {
    let mut out = Vec::new();
    let bytes = input.as_bytes();
    let mut i = 0;

    while i < bytes.len() {
        while i < bytes.len() && (bytes[i].is_ascii_whitespace() || bytes[i] == b',') {
            i += 1;
        }
        if i >= bytes.len() {
            break;
        }

        // Read first piece (could be a quoted value or a key/positional token)
        if bytes[i] == b'"' || bytes[i] == b'\'' {
            let val = read_quoted(input, &mut i);
            out.push((None, val));
            continue;
        }

        let start = i;
        while i < bytes.len()
            && !bytes[i].is_ascii_whitespace()
            && bytes[i] != b'='
            && bytes[i] != b','
        {
            i += 1;
        }
        let token = input[start..i].to_string();

        // Skip spaces around optional '='
        let save = i;
        while i < bytes.len() && bytes[i].is_ascii_whitespace() {
            i += 1;
        }
        if i < bytes.len() && bytes[i] == b'=' {
            i += 1;
            while i < bytes.len() && bytes[i].is_ascii_whitespace() {
                i += 1;
            }
            let val = if i < bytes.len() && (bytes[i] == b'"' || bytes[i] == b'\'') {
                read_quoted(input, &mut i)
            } else {
                let vstart = i;
                while i < bytes.len() && !bytes[i].is_ascii_whitespace() && bytes[i] != b',' {
                    i += 1;
                }
                input[vstart..i].to_string()
            };
            out.push((Some(token), val));
        } else {
            i = save;
            out.push((None, token));
        }
    }

    out
}

fn read_quoted(input: &str, i: &mut usize) -> String {
    let bytes = input.as_bytes();
    let q = bytes[*i];
    *i += 1;
    let mut out = String::new();
    while *i < bytes.len() && bytes[*i] != q {
        if bytes[*i] == b'\\' && *i + 1 < bytes.len() {
            *i += 1;
        }
        let ch = input[*i..].chars().next().unwrap();
        out.push(ch);
        *i += ch.len_utf8();
    }
    if *i < bytes.len() {
        *i += 1;
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_rust_attributes_and_doc_directives() {
        let lines = vec![
            r#"#[route("POST", "/api/orders")]"#,
            r#"#[auth("orders.create", redirect = "/login")]"#,
            r#"#[permission("orders.create", label = "Create Orders", group = "Orders")]"#,
            r#"#[admin(group = "Orders", kind = "import", title = "Import CSV", order = 5)]"#,
            r#"#[rate_limit(max = 30, decay = 60, key = "orders")]"#,
            r#"#[middleware("AuditMw,MetricsMw")]"#,
            r#"#[service("billing")]"#,
        ];
        let d = parse_leading_block(&lines);
        assert_eq!(d.route.as_ref().unwrap().method, "POST");
        assert_eq!(d.route.as_ref().unwrap().path, "/api/orders");
        assert_eq!(d.auth.as_ref().unwrap().ability.as_deref(), Some("orders.create"));
        assert_eq!(d.permissions.len(), 1);
        assert_eq!(d.permissions[0].label.as_deref(), Some("Create Orders"));
        assert_eq!(d.admin.as_ref().unwrap().panel_type, Some(AdminPanelType::ImportCsv));
        assert_eq!(d.rate_limit.as_ref().unwrap().max, 30);
        assert_eq!(d.middlewares, vec!["AuditMw", "MetricsMw"]);
        assert_eq!(d.service.as_deref(), Some("billing"));
    }

    #[test]
    fn a_field_of_the_consoles_form() {
        let d = parse_leading_block(&[
            r##"#[admin(group = "Shop", kind = "nonsense", hidden = true, danger = "TRUE", auto_load = false, unknown = 1)]"##,
            r##"#[field("status", label = "</script> é🫖", options = "new: Just made, , paid", required = 1, rows = "many", unknown = 2)]"##,
            r##"#[field(name = "n", type = "Range", min = -1.5, max = 9007199254740993, step = 0.5, rows = 7, required = no)]"##,
        ]);
        let a = d.admin.unwrap();
        assert_eq!((a.panel_type, a.hidden, a.danger, a.auto_load), (Some(AdminPanelType::Table), true, true, Some(false)), "a kind that isn't one is a table");
        let [status, n] = &d.fields[..] else { panic!("{:?}", d.fields.len()) };
        assert_eq!((status.name.as_str(), status.label.as_deref(), status.required, status.rows), ("status", Some("</script> é🫖"), Some(true), None));
        assert_eq!(status.options, [("new".into(), "Just made".into()), ("paid".into(), "paid".into())]);
        assert_eq!((n.name.as_str(), n.input.as_deref(), n.min.as_deref(), n.max.as_deref(), n.step.as_deref(), n.rows, n.required), ("n", Some("Range"), Some("-1.5"), Some("9007199254740993"), Some("0.5"), Some(7), Some(false)));
    }
}
