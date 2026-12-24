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

    /// The kind of this name, and a table for one that isn't known.
    pub fn from_str(s: &str) -> Self {
        Self::named(s).unwrap_or(AdminPanelType::Table)
    }

    fn named(s: &str) -> Option<Self> {
        Some(match s.trim().to_ascii_lowercase().as_str() {
            "stats" => AdminPanelType::Stats,
            "table" => AdminPanelType::Table,
            "chart" => AdminPanelType::Chart,
            "log" => AdminPanelType::Log,
            "detail" => AdminPanelType::Detail,
            "form" => AdminPanelType::Form,
            "import" | "csv" | "import_csv" => AdminPanelType::ImportCsv,
            "action" => AdminPanelType::Action,
            "custom" => AdminPanelType::Custom,
            _ => return None,
        })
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
    /// What it counts by. Only the visitor's address ("ip") can be
    pub by: Option<String>,
}

impl Default for RateLimitDirective {
    fn default() -> Self {
        Self {
            max: 60,
            decay_seconds: 60,
            key: None,
            by: None,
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
    read_leading_block(lines).0
}

/// The same, with what isn't written right: the number of the line, and what is wrong with it. A guard that only looks
/// like one must never leave a function open, so nothing is skipped.
pub(crate) fn read_leading_block(lines: &[&str]) -> (FunctionDirectives, Vec<(usize, String)>) {
    let mut out = FunctionDirectives::default();
    let mut wrong = Vec::new();
    for (i, raw) in lines.iter().enumerate() {
        let line = raw.trim();
        let read = match directive_in(line) {
            Ok(Some(Directive { text, attribute })) => read_directive(&mut out, &text, attribute),
            Ok(None) => {
                if let Some(doc) = line.strip_prefix("///").map(str::trim).filter(|d| !d.is_empty() && !d.starts_with('@') && out.doc_summary.is_none()) {
                    out.doc_summary = Some(doc.to_string());
                }
                Ok(())
            }
            Err(e) => Err(e),
        };
        wrong.extend(read.err().map(|e| (i, e)));
    }
    (out, wrong)
}

/// What an attribute or a comment says to Lyn, without its marks.
pub(crate) struct Directive {
    text: String,
    attribute: bool,
}

const NAMES: &[&str] = &["route", "auth", "permission", "admin", "field", "rate_limit", "ratelimit", "middleware", "service"];
/// Attributes that somebody could take for one of Lyn's, by what guards are called elsewhere.
const NOT_OURS: &[&str] = &["guest", "can", "cannot", "role", "roles", "ability", "guard", "gate", "protected", "login", "login_required", "signed_in", "authorize", "authenticated", "throttle", "limit", "get", "post", "put", "patch", "delete", "page", "endpoint"];
/// Attributes of Rust, and marks in comments, that are close to a name of Lyn's.
const CLOSE: &[&str] = &["path", "author", "authors"];
/// Words after an `@` in a comment that mean what they say there, however close they are to a name of Lyn's.
const WORDS: &[&str] = &["oauth", "auth0", "fields", "router", "routes", "device", "devices", "services", "admins"];

/// Whether an attribute of this name is Lyn's own, which Rust doesn't get to see.
pub(crate) fn is_lyn_attribute(name: &str) -> bool {
    NAMES.contains(&name)
}

/// Whether `attribute` (`#[...]`) is one of Lyn's own.
pub(crate) fn is_lyn_guard(attribute: &str) -> bool {
    !matches!(directive_in(attribute), Ok(None))
}

/// Where lines with `//lyn:` begin in spaces and comments.
pub(crate) fn marked_lines(source: &str, from: usize, to: usize) -> Vec<usize> {
    let mut at = from;
    let mut out = Vec::new();
    for line in source[from..to].split_inclusive('\n') {
        let text = line.trim_start();
        if text.starts_with("//lyn:") && !text.starts_with("//lyn::") {
            out.push(at + line.len() - text.len());
        }
        at += line.len();
    }
    out
}

/// The name of Lyn's that `word` is likely meant to be: a letter is wrong, missing, too many or in another place.
fn meant(word: &str) -> Option<&'static str> {
    let word = word.to_ascii_lowercase();
    let letters = |w: &str| {
        let mut l: Vec<char> = w.chars().collect();
        l.sort_unstable();
        l
    };
    if CLOSE.contains(&word.as_str()) || word.len() < 3 {
        return None;
    }
    NAMES.iter().find(|n| letters(n) == letters(&word) || crate::native::settings::distance(n, &word) <= if n.len() > 5 { 2 } else { 1 }).copied()
}

/// What a line in front of a function says to Lyn, if anything, or how it has to be written.
pub(crate) fn directive_in(line: &str) -> Result<Option<Directive>, String> {
    let line = line.trim();
    let word = |s: &str| s.chars().take_while(|c| c.is_ascii_alphanumeric() || *c == '_').collect::<String>();
    if let Some(rest) = line.strip_prefix("//lyn:").filter(|r| !r.starts_with(':')) {
        return Ok(Some(Directive { text: rest.trim().into(), attribute: false }));
    }
    if line.starts_with("//") || line.starts_with("/*") {
        let block = line.starts_with("/*");
        for l in line.lines() {
            let said = l.trim_start_matches(if block { &['*', ' ', '\t'][..] } else { &['/', '!', ' ', '\t'][..] });
            let said = if block { said.strip_prefix("/**").or_else(|| said.strip_prefix("/*")).unwrap_or(said).trim_start() } else { said };
            let lyn = said.get(..3).filter(|l| l.eq_ignore_ascii_case("lyn")).and_then(|_| said[3..].trim_start().strip_prefix(':')).filter(|r| !r.starts_with(':'));
            let name = word(lyn.or_else(|| said.strip_prefix('@')).unwrap_or("").trim_start());
            let known = NAMES.contains(&name.to_ascii_lowercase().as_str());
            if lyn.is_none() && line.starts_with("///") && known {
                return Ok(Some(Directive { text: said[1..].trim().into(), attribute: false }));
            }
            let near = meant(&name).filter(|_| lyn.is_some() || !WORDS.contains(&name.to_ascii_lowercase().as_str()));
            if known || near.is_some() {
                return Err(format!("this comment says nothing to Lyn: write #[{0}...] or //lyn:{0}, without a space before `lyn`", if known { name.to_ascii_lowercase() } else { near.unwrap_or("").into() }));
            }
        }
        return Ok(None);
    }
    let Some(inner) = line.strip_prefix("#!").or_else(|| line.strip_prefix('#')).and_then(|l| l.trim_start().strip_prefix('[')) else { return Ok(None) };
    let inner = crate::native::items::strip_comments(inner.strip_suffix(']').unwrap_or(inner));
    let inner = inner.trim();
    // `#[lyn::route("/")]`
    let ours = inner.strip_prefix("lyn").and_then(|r| r.trim_start().strip_prefix("::")).map(str::trim_start);
    let text = ours.unwrap_or(inner);
    let name = word(text);
    if ours.is_none() && text[name.len()..].trim_start().starts_with("::") {
        return Ok(None); // (one of another crate)
    }
    if name == "cfg_attr" {
        let sets = |n: &str| text.split(|c: char| !(c.is_ascii_alphanumeric() || c == '_')).any(|w| w == n);
        return match NAMES.iter().find(|n| sets(n)) {
            Some(n) => Err(format!("#[cfg_attr] can't set #[{n}]: write it itself")),
            None => Ok(None),
        };
    }
    if NAMES.contains(&name.as_str()) {
        if line.starts_with("#!") {
            return Err(format!("#![{name}] is for a whole file, which Lyn doesn't have: write #[{name}] above each function"));
        }
        return Ok(Some(Directive { text: text.into(), attribute: true }));
    }
    match meant(&name) {
        Some(n) => Err(format!("there is no attribute #[{name}]: is it #[{n}]?")),
        None if ours.is_some() || NOT_OURS.contains(&name.as_str()) => Err(format!("Lyn has no attribute #[{name}]. It has {}", NAMES.iter().filter(|n| **n != "ratelimit").map(|n| format!("#[{n}]")).collect::<Vec<_>>().join(", "))),
        None => Ok(None),
    }
}

/// A value in a directive, with its key when it has one.
struct Token {
    key: Option<String>,
    value: String,
}

/// The values of a directive by the names of its options. `inline`: the ones that need no name, in their order; `named`: how each option can be written.
fn options(kind: &str, tokens: Vec<Token>, inline: &[&'static str], named: &[(&str, &'static str)]) -> Result<Vec<(&'static str, String)>, String> {
    let takes = || {
        let mut all: Vec<&str> = Vec::new();
        named.iter().for_each(|(_, n)| if !all.contains(n) { all.push(n) });
        all.join(", ")
    };
    let mut out: Vec<(&'static str, String)> = Vec::new();
    let mut next = inline.iter();
    for Token { key, value } in tokens {
        let of = match key {
            Some(k) => named.iter().find(|(n, _)| k.eq_ignore_ascii_case(n)).map(|n| n.1).ok_or_else(|| format!("#[{kind}] has no option `{k}`: it takes {}", takes()))?,
            None => next.next().copied().ok_or_else(|| format!("#[{kind}] can't have {value:?} there: it takes {}", takes()))?,
        };
        if out.iter().any(|(n, _)| *n == of) {
            return Err(format!("#[{kind}] says `{of}` twice"));
        }
        out.push((of, value));
    }
    Ok(out)
}

fn filled(kind: &str, option: &str, v: String) -> Result<String, String> {
    if v.trim().is_empty() { Err(format!("#[{kind}] has an empty `{option}`")) } else { Ok(v) }
}

fn number<T: std::str::FromStr>(kind: &str, option: &str, v: &str) -> Result<T, String> {
    v.replace('_', "").parse().map_err(|_| format!("#[{kind}]: `{option}` must be a number, not {v:?}"))
}

fn yes_or_no(kind: &str, option: &str, v: &str) -> Result<bool, String> {
    match v.to_ascii_lowercase().as_str() {
        "true" | "1" | "yes" => Ok(true),
        "false" | "0" | "no" => Ok(false),
        _ => Err(format!("#[{kind}]: `{option}` must be true or false, not {v:?}")),
    }
}

fn read_directive(out: &mut FunctionDirectives, text: &str, attribute: bool) -> Result<(), String> {
    let name: String = text.chars().take_while(|c| !c.is_whitespace() && !matches!(c, '(' | '=' | '[' | '{')).collect();
    let kind = name.to_ascii_lowercase();
    let rest = text[name.len()..].trim();
    if !NAMES.contains(&kind.as_str()) {
        return Err(match meant(&name) {
            Some(n) => format!("there is no //lyn:{name}: is it //lyn:{n}?"),
            None => format!("there is no //lyn:{name}"),
        });
    }
    let kind = if kind == "ratelimit" { "rate_limit" } else { kind.as_str() };
    let args = match rest.strip_prefix('(').and_then(|r| r.strip_suffix(')')) {
        Some(args) => args,
        None if rest.is_empty() || !attribute && !rest.starts_with('(') => rest,
        None => return Err(format!("#[{kind}] isn't written right: its options are in brackets, as in #[{kind}(...)]")),
    };
    let tokens = tokens(args).map_err(|e| format!("#[{kind}]: {e}"))?;
    let once = |there: bool| if there { Err(format!("there are two #[{kind}] on this function: put what they say into one")) } else { Ok(()) };
    match kind {
        "route" => {
            once(out.route.is_some())?;
            // (the method needs no name when it comes first)
            let first_is_method = tokens.first().is_some_and(|t| t.key.is_none() && is_http_method(&t.value));
            let named = &[("method", "method"), ("path", "path")];
            let (mut method, mut path) = (None, None);
            for (n, v) in options(kind, tokens, if first_is_method { &["method", "path"] } else { &["path"] }, named)? {
                if n == "method" { method = Some(v) } else { path = Some(v) }
            }
            let path = path.filter(|p| p.starts_with('/')).ok_or("#[route] needs an address that begins with /, as in #[route(\"GET\", \"/tasks\")]")?;
            if let Some(m) = method.as_ref().filter(|m| !is_http_method(m)) {
                return Err(format!("#[route]: {m:?} is no method"));
            }
            out.route = Some(RouteDirective { method: method.map_or("GET".into(), |m| m.to_ascii_uppercase()), path });
        }
        "auth" => {
            once(out.auth.is_some())?;
            // (closed also when the rest is wrong)
            let auth = out.auth.insert(AuthDirective::default());
            for (n, v) in options(kind, tokens, &["ability"], &[("ability", "ability"), ("redirect", "redirect")])? {
                if n == "ability" {
                    auth.ability = Some(filled(kind, n, v)?);
                } else if crate::http::security::is_local_redirect(&v) {
                    auth.redirect = Some(v);
                } else {
                    return Err(format!("#[auth]: `redirect` must be a path of this site, not {v:?}"));
                }
            }
        }
        "permission" => {
            let mut p = PermissionDirective { key: String::new(), label: None, group: None, description: None };
            for (n, v) in options(kind, tokens, &["key"], &[("key", "key"), ("label", "label"), ("group", "group"), ("category", "group"), ("description", "description")])? {
                match n {
                    "key" => p.key = v,
                    "label" => p.label = Some(v),
                    "group" => p.group = Some(v),
                    _ => p.description = Some(v),
                }
            }
            if p.key.trim().is_empty() {
                return Err("#[permission] needs the permission's key, as in #[permission(\"tasks.create\")]".into());
            }
            out.permissions.push(p);
        }
        "admin" => {
            let adm = out.admin.get_or_insert_with(AdminDirective::default);
            let named = &[
                ("group", "group"), ("kind", "kind"), ("type", "kind"), ("title", "title"), ("description", "description"), ("icon", "icon"), ("order", "order"),
                ("group_order", "group_order"), ("grouporder", "group_order"), ("columns", "columns"), ("confirm", "confirm"), ("danger", "danger"), ("hidden", "hidden"),
                ("ability", "ability"), ("submit_label", "submit_label"), ("submitlabel", "submit_label"), ("auto_load", "auto_load"), ("autoload", "auto_load"),
            ];
            for (n, v) in options(kind, tokens, &[], named)? {
                match n {
                    "group" => adm.group = v,
                    "kind" => adm.panel_type = Some(AdminPanelType::named(&v).ok_or_else(|| format!("#[admin] has no kind {v:?}: it is stats, table, chart, log, detail, form, import, action or custom"))?),
                    "title" => adm.title = Some(v),
                    "description" => adm.description = Some(v),
                    "icon" => adm.icon = Some(v),
                    "order" => adm.order = number(kind, n, &v)?,
                    "group_order" => adm.group_order = Some(number(kind, n, &v)?),
                    "columns" => adm.columns = Some(v),
                    "confirm" => adm.confirm = Some(v),
                    "danger" => adm.danger = yes_or_no(kind, n, &v)?,
                    "hidden" => adm.hidden = yes_or_no(kind, n, &v)?,
                    "ability" => adm.ability = Some(filled(kind, n, v)?),
                    "submit_label" => adm.submit_label = Some(v),
                    _ => adm.auto_load = Some(yes_or_no(kind, n, &v)?),
                }
            }
        }
        "field" => {
            let mut f = FieldDirective::default();
            let named = &[
                ("name", "name"), ("input", "input"), ("type", "input"), ("label", "label"), ("options", "options"), ("placeholder", "placeholder"), ("help", "help"), ("default", "default"),
                ("required", "required"), ("min", "min"), ("max", "max"), ("step", "step"), ("rows", "rows"),
            ];
            for (n, v) in options(kind, tokens, &["name"], named)? {
                match n {
                    "name" => f.name = v,
                    "input" => f.input = Some(v),
                    "label" => f.label = Some(v),
                    "options" => {
                        f.options = v.split(',').map(str::trim).filter(|o| !o.is_empty()).map(|o| o.split_once(':').map_or((o.to_string(), o.to_string()), |(v, l)| (v.trim().to_string(), l.trim().to_string()))).collect();
                    }
                    "placeholder" => f.placeholder = Some(v),
                    "help" => f.help = Some(v),
                    "default" => f.default = Some(v),
                    "required" => f.required = Some(yes_or_no(kind, n, &v)?),
                    "min" => f.min = Some(v),
                    "max" => f.max = Some(v),
                    "step" => f.step = Some(v),
                    _ => f.rows = Some(number(kind, n, &v)?),
                }
            }
            f.name = filled(kind, "name", f.name)?;
            out.fields.push(f);
        }
        "rate_limit" => {
            once(out.rate_limit.is_some())?;
            let rl = out.rate_limit.insert(RateLimitDirective::default());
            let named = &[("max", "max"), ("decay", "decay"), ("decay_seconds", "decay"), ("decayseconds", "decay"), ("key", "key"), ("by", "by")];
            for (n, v) in options(kind, tokens, &["max", "decay", "key"], named)? {
                match n {
                    "max" => rl.max = number(kind, n, &v)?,
                    "decay" => rl.decay_seconds = number(kind, n, &v)?,
                    "key" => rl.key = Some(filled(kind, n, v)?),
                    _ => rl.by = Some(v),
                }
            }
            if rl.decay_seconds == 0 {
                return Err("#[rate_limit]: `decay` is how many seconds `max` is for, so it can't be 0".into());
            }
        }
        "middleware" => {
            let before = out.middlewares.len();
            for Token { key, value } in tokens {
                if key.as_ref().is_some_and(|k| !k.eq_ignore_ascii_case("name")) {
                    return Err(format!("#[middleware] has no option `{}`: it takes the names of middlewares", key.unwrap_or_default()));
                }
                out.middlewares.extend(value.split(',').map(str::trim).filter(|s| !s.is_empty()).map(str::to_string));
            }
            if out.middlewares.len() == before {
                return Err("#[middleware] needs a name, as in #[middleware(\"audit\")]".into());
            }
        }
        _ => {
            once(out.service.is_some())?;
            let name = options(kind, tokens, &["name"], &[("name", "name")])?.pop().map(|o| o.1).unwrap_or_default();
            out.service = Some(filled(kind, "name", name)?);
        }
    }
    Ok(())
}

fn is_http_method(s: &str) -> bool {
    matches!(
        s.to_ascii_uppercase().as_str(),
        "GET" | "POST" | "PUT" | "PATCH" | "DELETE" | "HEAD" | "OPTIONS" | "ANY"
    )
}

/// Values between commas or spaces: `"text"`, `word`, `key = "text"` or `key=word`.
fn tokens(input: &str) -> Result<Vec<Token>, String> {
    let mut out = Vec::new();
    let mut rest = input.trim_start_matches(|c: char| c.is_whitespace() || c == ',');
    while !rest.is_empty() {
        let mut key = None;
        let mut value = read_value(&mut rest)?;
        if let Some(after) = rest.trim_start().strip_prefix('=') {
            if value.1 || value.0.is_empty() || value.0.contains(|c: char| !(c.is_ascii_alphanumeric() || c == '_')) {
                return Err(format!("{:?} can't stand before a =", value.0));
            }
            rest = after.trim_start();
            key = Some(value.0);
            value = read_value(&mut rest)?;
        }
        if value.0.is_empty() && !value.1 {
            return Err(match (key, rest.chars().next()) {
                (Some(k), _) => format!("`{k}` has no value"),
                (_, c) => format!("{:?} can't stand there", c.unwrap_or(' ')),
            });
        }
        if !rest.is_empty() && !rest.starts_with(|c: char| c.is_whitespace() || c == ',') {
            return Err(format!("{:?} can't stand behind {:?}", rest.chars().next().unwrap_or(' '), value.0));
        }
        out.push(Token { key, value: value.0 });
        rest = rest.trim_start_matches(|c: char| c.is_whitespace() || c == ',');
    }
    Ok(out)
}

/// The value at the start of `rest`, which goes on behind it, and whether it is in quotes.
fn read_value(rest: &mut &str) -> Result<(String, bool), String> {
    let Some(quote) = rest.chars().next().filter(|c| matches!(c, '"' | '\'')) else {
        let end = rest.find(|c: char| c.is_whitespace() || matches!(c, ',' | '=' | '"' | '\'' | '(' | ')' | '[' | ']' | '#' | '&' | '!')).unwrap_or(rest.len());
        let (word, after) = rest.split_at(end);
        *rest = after;
        return Ok((word.to_string(), false));
    };
    let mut out = String::new();
    let mut chars = rest[1..].char_indices();
    while let Some((i, c)) = chars.next() {
        if c == quote {
            *rest = &rest[1 + i + 1..];
            return Ok((out, true));
        }
        out.push(if c == '\\' { chars.next().map_or(c, |n| n.1) } else { c });
    }
    Err("a quote isn't closed".into())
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
            r##"#[admin(group = "Shop", kind = "Stats", hidden = true, danger = "TRUE", auto_load = false)]"##,
            r##"#[field("status", label = "</script> é🫖", options = "new: Just made, , paid", required = 1)]"##,
            r##"#[field(name = "n", type = "Range", min = -1.5, max = 9007199254740993, step = 0.5, rows = 7, required = no)]"##,
        ]);
        let a = d.admin.unwrap();
        assert_eq!((a.panel_type, a.hidden, a.danger, a.auto_load), (Some(AdminPanelType::Stats), true, true, Some(false)));
        assert_eq!(AdminPanelType::from_str("nonsense"), AdminPanelType::Table);
        let [status, n] = &d.fields[..] else { panic!("{:?}", d.fields.len()) };
        assert_eq!((status.name.as_str(), status.label.as_deref(), status.required, status.rows), ("status", Some("</script> é🫖"), Some(true), None));
        assert_eq!(status.options, [("new".into(), "Just made".into()), ("paid".into(), "paid".into())]);
        assert_eq!((n.name.as_str(), n.input.as_deref(), n.min.as_deref(), n.max.as_deref(), n.step.as_deref(), n.rows, n.required), ("n", Some("Range"), Some("-1.5"), Some("9007199254740993"), Some("0.5"), Some(7), Some(false)));
    }

    /// What is misspelt, or written as nobody reads it, is an error: never no guard or a weaker one.
    #[test]
    fn a_guard_that_isnt_right_is_an_error() {
        for (line, says) in [
            (r#"#[permission(kee = "x")]"#, "no option `kee`: it takes key, label, group, description"),
            (r#"#[permission(label = "x")]"#, "needs the permission's key"),
            ("#[permission]", "needs the permission's key"),
            (r#"#[permission("a", "b")]"#, "can't have \"b\" there"),
            ("#![auth]", "#![auth] is for a whole file"),
            (r#"#! [auth("admin")]"#, "is for a whole file"),
            ("//lyn:atuh admin", "there is no //lyn:atuh: is it //lyn:auth?"),
            ("//lyn:guest", "there is no //lyn:guest"),
            ("//lyn:auth:admin", "there is no //lyn:auth:admin"),
            ("// lyn:auth admin", "write #[auth...] or //lyn:auth"),
            ("//Lyn:auth", "says nothing to Lyn"),
            ("/// lyn: auth admin", "says nothing to Lyn"),
            ("//! lyn:atuh", "write #[auth...]"),
            ("// lyn:fields a", "write #[field...]"),
            ("// @auth admin", "says nothing to Lyn"),
            ("/* lyn:auth admin */", "says nothing to Lyn"),
            ("/**\n * Orders\n * @permission orders\n */", "write #[permission...]"),
            ("/// @atuh", "says nothing to Lyn"),
            ("#[middleware]", "needs a name"),
            (r#"#[middleware("")]"#, "needs a name"),
            (r#"#[middleware(nam = "audit")]"#, "no option `nam`"),
            (r#"#[auth = "admin"]"#, "in brackets"),
            (r#"#[auth["admin"]]"#, "in brackets"),
            (r#"#[auth("admin") x]"#, "in brackets"),
            (r#"#[auth(role = "admin")]"#, "no option `role`: it takes ability, redirect"),
            (r#"#[auth(abilty = "x")]"#, "no option `abilty`"),
            (r#"#[auth("a", "b")]"#, "can't have \"b\" there"),
            (r#"#[auth("a", ability = "b")]"#, "says `ability` twice"),
            (r#"#[auth("")]"#, "empty `ability`"),
            (r#"#[auth(ability = )]"#, "`ability` has no value"),
            (r#"#[auth(= "x")]"#, "can't stand"),
            (r#"#[auth("a" = "b")]"#, "can't stand before a ="),
            (r#"#[auth(r"admin")]"#, "can't stand behind \"r\""),
            (r#"#[auth(any("a"))]"#, "can't stand behind \"any\""),
            (r#"#[auth(!admin)]"#, "'!' can't stand there"),
            (r#"#[auth(redirect = "https://other.example")]"#, "a path of this site"),
            ("//lyn:auth \"admin", "isn't closed"),
            (r#"#[admin("Save", abillity = "x")]"#, "can't have \"Save\" there"),
            (r#"#[admin(abillity = "x")]"#, "no option `abillity`"),
            (r#"#[admin(ability = " ")]"#, "empty `ability`"),
            (r#"#[admin(kind = "tabel")]"#, "no kind \"tabel\""),
            ("#[admin(hidden)]", "can't have \"hidden\" there"),
            ("#[admin(hidden = maybe)]", "must be true or false"),
            ("#[admin(order = first)]", "must be a number"),
            ("#[rate_limit(max = many)]", "`max` must be a number, not \"many\""),
            ("#[rate_limit(max = -1)]", "must be a number"),
            ("#[rate_limit(5, 0)]", "can't be 0"),
            ("#[rate_limit(max = 5, per = 60)]", "no option `per`"),
            (r#"#[field("a", requird = true)]"#, "no option `requird`"),
            (r#"#[field(label = "A")]"#, "empty `name`"),
            (r#"#[field("a", rows = "many")]"#, "must be a number"),
            ("#[route]", "needs an address"),
            (r#"#[route("GTE", "/x")]"#, "can't have \"/x\" there"),
            (r#"#[route(method = "GTE", path = "/x")]"#, "is no method"),
            (r#"#[route("/x", "POST")]"#, "can't have \"POST\" there"),
            (r#"#[route("GET", "x")]"#, "begins with /"),
            ("#[service]", "empty `name`"),
            ("#[atuh]", "there is no attribute #[atuh]: is it #[auth]?"),
            ("#[Auth]", "is it #[auth]?"),
            ("#[permissions(\"x\")]", "is it #[permission]?"),
            ("#[guest]", "Lyn has no attribute #[guest]"),
            ("#[lyn::protect]", "Lyn has no attribute #[protect]"),
            (r#"#[cfg_attr(debug_assertions, auth("admin"))]"#, "#[cfg_attr] can't set #[auth]"),
        ] {
            let (_, wrong) = read_leading_block(&["/// Orders", line]);
            assert!(wrong.len() == 1 && wrong[0].0 == 1 && wrong[0].1.contains(says), "{line}: {wrong:?}");
        }
        for two in [["#[auth(\"admin\")]", "#[auth(redirect = \"/login\")]"], ["//lyn:auth admin", "#[auth]"], ["#[rate_limit(5)]", "#[rate_limit(50)]"], ["#[service(\"a\")]", "#[service(\"b\")]"], ["#[route(\"/a\")]", "#[route(\"/b\")]"]] {
            let (_, wrong) = read_leading_block(&two);
            assert!(wrong.len() == 1 && wrong[0].0 == 1 && wrong[0].1.starts_with("there are two #["), "{two:?}: {wrong:?}");
        }
        assert!(parse_leading_block(&["#[auth(role = \"admin\")]"]).auth.is_some(), "closed anyway");
    }

    /// Every form of the guides, and what isn't Lyn's.
    #[test]
    fn forms_that_are_right() {
        let of = |line: &str| {
            let (d, wrong) = read_leading_block(&[line]);
            assert!(wrong.is_empty(), "{line}: {wrong:?}");
            d
        };
        for line in ["#[auth(\"admin\")]", "#[ auth ( ability = \"admin\" , ) ]", "#[lyn::auth(\"admin\")]", "#[lyn :: auth(admin)]", "//lyn:auth admin", "//lyn: auth(\"admin\")", "/// @auth admin", "#[auth(/* who, \"x\" */ \"admin\" // or nobody\n)]"] {
            assert_eq!(of(line).auth.unwrap().ability.as_deref(), Some("admin"), "{line}");
        }
        assert_eq!(of("#[auth(redirect = \"/login\")]").auth, Some(AuthDirective { ability: None, redirect: Some("/login".into()) }));
        assert_eq!(of("#[auth()]").auth, Some(AuthDirective::default()));
        for (line, method) in [("#[route(\"/x/{id}\")]", "GET"), ("#[route(\"post\", \"/x/{id}\")]", "POST"), ("#[route(path = \"/x/{id}\", method = \"POST\")]", "POST"), ("//lyn:route PUT /x/{id}", "PUT")] {
            assert_eq!(of(line).route, Some(RouteDirective { method: method.into(), path: "/x/{id}".into() }), "{line}");
        }
        for line in ["#[rate_limit(max = 1_000, decay = 30, key = \"k\")]", "//lyn:ratelimit 1000 30 k", "#[ratelimit(1000, 30, by = \"ip\", key = \"k\")]"] {
            let r = of(line).rate_limit.unwrap();
            assert_eq!((r.max, r.decay_seconds, r.key.as_deref()), (1000, 30, Some("k")), "{line}");
        }
        assert_eq!(of("#[rate_limit]").rate_limit, Some(RateLimitDirective::default()));
        assert_eq!(of("#[middleware(\"a\", \"b, c\")]").middlewares, ["a", "b", "c"]);
        assert_eq!(read_leading_block(&["#[admin(group = \"A\")]", "#[admin(title = \"B\")]"]).0.admin.map(|a| (a.group, a.title)), Some(("A".into(), Some("B".into()))));
        for line in [
            "#[derive(Clone)]", "#[allow(dead_code)]", "#![allow(unused)]", "#[path = \"a.rs\"]", "#[serde(rename = \"auth\")]", "#[tokio::main]", "#[other::auth(role = \"x\")]", "#[inline]", "#[cfg(test)]",
            "#[cfg_attr(test, allow(unused))]", "#[must_use]", "#[test]", "// #[auth] comes later", "// lyn::auth has it", "//lyn::auth", "/// @param who asks", "/// @author Ann", "// @oauth the provider", "/// @fields id, name", "// @Device any", "/* @routes of the shop */", "// The admin's: ask her", "/* #[auth] */", "/*\n//lyn:auth\n*/", "// @", "//", "///", "é", "#", "#[]",
        ] {
            assert_eq!(FunctionDirectives { doc_summary: None, ..of(line) }, FunctionDirectives::default(), "{line}");
        }
    }
}
