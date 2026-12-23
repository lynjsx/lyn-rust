//! What Studio's and the Admin Console's pages show that differs between Lyn ports: the framework's name, language and
//! file extension, the sections this port has, and the texts and code samples in Rust. The pages themselves
//! (`src/dev/ui/*`) are the same files in every port: lyn-php's `docs/studio-api.md` describes what they ask.
//!
//! Texts are HTML written here (never a user's data): the pages put them in as they are.

use crate::core::escape_html;
use crate::json::Json;

pub(crate) const STUDIO_HTML: &str = include_str!("ui/studio.html");
/// The component graph view, which goes into Studio's page
pub(crate) const GRAPH_JS: &str = include_str!("ui/studio-graph.js");
pub(crate) const ADMIN_HTML: &str = include_str!("ui/admin.html");
pub(crate) const LOGIN_HTML: &str = include_str!("ui/admin-login.html");
pub(crate) const FORBIDDEN_HTML: &str = include_str!("ui/admin-forbidden.html");
const ADMIN_DOCS: &str = include_str!("admin-docs.json");

/// Every section of Studio (tab.section); the page hides those a port leaves out.
pub const STUDIO_FEATURES: [&str; 28] = [
    "overview.summary", "overview.env", "overview.cache",
    "routes.pages", "routes.endpoints", "routes.rpc", "routes.services", "routes.playground",
    "graph",
    "auth.impersonation", "auth.matrix", "auth.global", "auth.builtin",
    "db.tables", "db.sql", "db.migrations", "db.queue",
    "ui.catalog", "ui.remote", "ui.crud", "ui.export", "ui.install",
    "activity.live", "activity.schedules", "activity.mail",
    "profiler",
    "diagnostics", "diagnostics.files",
];

/// Every feature of the Admin Console; the page hides the tabs of those a port leaves out.
pub const ADMIN_FEATURES: [&str; 8] = ["groups", "login", "devLogin", "rbac", "rbac.inspect", "docs", "csv.import", "csv.export"];

/// Fills the placeholders of a page in one pass, so that a value which holds another placeholder's name stays as it is.
pub(crate) fn fill(page: &str, values: &[(&str, &str)]) -> String {
    let mut out = String::with_capacity(page.len() + values.iter().map(|v| v.1.len()).sum::<usize>());
    let mut rest = page;
    while let Some(at) = rest.find("__") {
        out.push_str(&rest[..at]);
        rest = &rest[at..];
        match values.iter().find(|(name, _)| rest.starts_with(name)) {
            Some((name, value)) => {
                out.push_str(value);
                rest = &rest[name.len()..];
            }
            None => {
                out.push('_');
                rest = &rest[1..];
            }
        }
    }
    out.push_str(rest);
    out
}

/// JSON that can stand in a `<script>`: nothing in it ends the element or a string of the page.
pub(crate) fn script_json(v: &Json) -> String {
    let json = v.to_json_string();
    let mut out = String::with_capacity(json.len());
    let mut chars = json.chars();
    let mut inside = false;
    while let Some(c) = chars.next() {
        match c {
            '\\' => match chars.next() {
                Some('"') => out.push_str("\\u0022"),
                Some(next) => {
                    out.push('\\');
                    out.push(next);
                }
                None => {}
            },
            '"' => {
                inside = !inside;
                out.push('"');
            }
            '<' | '>' | '&' | '\'' if inside => out.push_str(&format!("\\u{:04X}", c as u32)),
            c => out.push(c),
        }
    }
    out
}

pub(crate) fn studio_page() -> String {
    fill(STUDIO_HTML, &[("__STUDIO_GRAPH_JS__", GRAPH_JS)])
}

pub(crate) fn admin_page(prefix: &str, title: &str) -> String {
    fill(ADMIN_HTML, &[("__BASE_JSON__", &script_json(&prefix.into())), ("__ADMIN_TITLE__", &escape_html(title)), ("__ADMIN_PREFIX__", &escape_html(prefix))])
}

pub(crate) fn login_page(prefix: &str, title: &str, login: &Json) -> String {
    let (base, login) = (script_json(&prefix.into()), script_json(login));
    fill(LOGIN_HTML, &[("__BASE_JSON__", &base), ("__ADMIN_TITLE__", &escape_html(title)), ("__ADMIN_PREFIX__", &escape_html(prefix)), ("__LOGIN_JSON__", &login)])
}

pub(crate) fn forbidden_page(prefix: &str, title: &str, reason: &str) -> String {
    fill(FORBIDDEN_HTML, &[("__BASE_JSON__", &script_json(&prefix.into())), ("__ADMIN_TITLE__", &escape_html(title)), ("__REASON__", &escape_html(reason))])
}

/// The `framework` object of Studio's overview and of the Admin Console's schema.
/// `extension`: of the project's files, as in its lyn.json.
pub fn framework(extension: &str) -> Json {
    let keywords = ["fn", "let", "mut", "pub", "struct", "impl", "enum", "match", "crate", "mod", "use", "trait", "dyn", "ref", "self", "Self", "Some", "None", "Ok", "Err", "String", "Vec", "Option", "Result", "Node", "lyn", "lynrs", "cargo", "derive"];
    Json::from_pairs([
        ("name", Json::from("Lyn Rust")),
        ("id", Json::from("lyn-rust")),
        ("lang", Json::from("rust")),
        ("version", Json::from(env!("CARGO_PKG_VERSION"))),
        ("fileExt", Json::from(format!(".{extension}"))),
        ("runtime", Json::from("Rust")),
        ("runtimeVersion", Json::from(option_env!("LYN_RUSTC_VERSION").unwrap_or("unknown"))),
        ("componentsRepo", Json::from(crate::ui::remote::DEFAULT_REPO)),
        ("keywords", Json::from(keywords.to_vec())),
    ])
}

pub(crate) fn features(of: &[&str]) -> Json {
    Json::from(of.to_vec())
}

fn texts(list: &[(&str, &str)]) -> Json {
    Json::from_pairs(list.iter().map(|(k, v)| (*k, Json::from(*v))))
}

pub fn studio_text() -> Json {
    texts(&[
        ("envEmpty", "No .env variables loaded. Put them in <code>.env</code>, in the project's folder."),
        ("cacheEmpty", "Nothing is cached. Keep a slow result with <code>cache.remember(\"key\", 60, || ...)</code>."),
        ("servicesEmpty", "No microservices. Put <code>#[service(\"billing\")]</code> on server functions, and start with <code>lynrs serve --split</code> or name them in <code>LYN_SPLIT_SERVICES</code>."),
        ("rpcPlaceholder", "Server function name (e.g. save_name)"),
        ("middlewareEmpty", "No global middlewares registered via <code>s.middleware_everywhere(|req, next| next(req))</code>."),
        ("accountsEmpty", "No accounts discovered. Call <code>s.open_auth()?</code> in app/boot.rs, or list your own with <code>s.users(|| vec![lyn::admin::ConsoleUser { .. }])</code>."),
        ("dbNotConnected", "No database connected. Call <code>s.open_db()?</code> in app/boot.rs, or set <code>\"database\": \"database/app.sqlite\"</code> in lyn.json."),
        ("queueEmpty", "No active or delayed jobs in queue. Dispatch jobs with <code>queue.dispatch(\"send_email\", payload, lyn::queue::DispatchOptions::default())</code>."),
        ("queueProgressEmpty", "No tracked progress yet. Call <code>job.progress(40, \"Half way\", None)</code> inside a job handler."),
        ("liveEmpty", "No channels. Pages may follow one after <code>s.live.channel(\"orders\", |req, _| req.user_id.is_some());</code> in app/boot.rs."),
        ("liveEventsEmpty", "No events yet. The app sends one with <code>publish(\"orders\")</code>, and one with a value with <code>s.live.publish(\"orders\", json)</code>."),
        ("schedulesEmpty", "No scheduled tasks. Add one with <code>s.schedule.daily_at(\"clean-up\", 3, 0, || clean_up());</code> in app/boot.rs."),
        ("schedulesNote", "Due tasks run while <code>lynrs schedule:work</code> runs, or when cron calls <code>lynrs schedule:run</code> every minute. The dev server doesn't start them. Run now runs a task in a process of its own: only an app with a database (<code>s.open_db()</code>) keeps a task that mustn't overlap from running next to one of the scheduler's."),
        ("mailEmpty", "No mail yet. Mail sent with <code>mailer.send(&amp;message)</code> shows here; queued mail does once <code>lynrs queue:work</code> has sent it."),
        ("crudAuthLabel", "Protect with <code>#[auth]</code>"),
        ("bundlePlaceholder", r#"{"schema":"lyn-ui/v1","name":"MyCard","source":"pub fn MyCard(title: &str) -> Node { ..."}"#),
    ])
}

pub fn admin_text() -> Json {
    texts(&[
        ("emptyTitle", "Quickstart — Mark Endpoints &amp; Functions with #[admin]"),
        ("emptyIntro", "No admin endpoints or functions were discovered yet. Add <code>#[admin(...)]</code> above any <code>#[route]</code> endpoint or plain function of a <code>.lynrs</code> file (or make endpoints under <code>/api/admin/*</code>):"),
        ("emptyCode", r#"// ui/admin/users.lynrs
use std::collections::HashMap;

#[admin(group = "Users", kind = "table", title = "All Users")]
#[route("GET", "/api/admin/users")]
pub fn list_users(search: Option<String>) -> Vec<User> { ... }

#[admin(group = "Users", kind = "import", title = "Import Users CSV", columns = "name, email, role")]
pub fn import_users(rows: Vec<HashMap<String, String>>, dry_run: bool) -> Result<String, String> { ... }
"#),
        ("discoveryAttribute", "#[admin]"),
        ("discoveryRegistered", "s.admin.register(...)"),
        // {name} raw; {nameJson}, {iconJson}, {descriptionJson} as JSON strings; {order}, {nextOrder} numbers; {slug} the
        // group's slug and {slugIdent} the slug with _ for what isn't a letter or digit
        ("groupSnippet", r#"// app/boot.rs, in setup(): the tab "{name}"
s.admin.register_group(lyn::admin::AdminGroupMeta {
    name: {nameJson}.into(),
    icon: {iconJson}.into(),
    order: {order},
    description: {descriptionJson}.into(),
});

// Add another function to this tab (in a source file):
#[admin(group = {nameJson}, kind = "table", title = "New Panel", order = {nextOrder})]
#[route("GET", "/api/admin/{slug}/example")]
pub fn example_{slugIdent}() -> Vec<String> {
    Vec::new()
}
"#),
        ("permissionAttr", "#[permission]"),
        ("rbacDbWarn", "<strong>Database not connected:</strong> Roles and User Groups are kept until the app restarts. Keep them with <code>let db = s.open_db()?; s.permissions.attach_db(db)?;</code> in app/boot.rs."),
        ("rbacNoPermissions", "No permission objects match. Add <code>#[permission(\"key\")]</code> to a function, <code>&lt;div permission=\"key\"&gt;</code> or <code>is_allowed(\"key\")</code> in a <code>.lynrs</code> component, or define a custom permission object in the Permission Objects tab."),
    ])
}

/// The Admin Console's Docs tab: sections of HTML with the tokens that the page fills in.
pub fn admin_docs() -> Json {
    Json::parse(ADMIN_DOCS).ok().and_then(|d| d.get("sections").cloned()).unwrap_or_else(Json::array)
}

/// The "Built-in" list of Studio's Auth & Middleware tab.
pub fn builtin_middlewares() -> Json {
    let of = |name: &str, usage: &str, description: &str| Json::from_pairs([("name", Json::from(name)), ("usage", Json::from(usage)), ("description", Json::from(description))]);
    Json::Array(vec![
        of("SecurityHeaders", "s.app.with_security_headers(lyn::http::SecurityHeaders::default().with_override(\"Content-Security-Policy\", \"default-src 'self'\"));", "Every answer gets X-Content-Type-Options, X-Frame-Options, Referrer-Policy and Cross-Origin-Opener-Policy, and HSTS over HTTPS"),
        of("Cors", "s.app.with_cors(lyn::http::Cors { allowed_origins: vec![\"https://example.com\".into()], ..Default::default() });", "CORS headers for the origins you name, and the answers to preflight requests"),
        of("#[auth]", "#[auth]  or  #[auth(\"admin\", redirect = \"/login\")]", "Needs a signed-in user, and optionally an ability of s.ability(...): 401 and 403, or a redirect on pages"),
        of("#[permission]", "#[permission(\"orders.refund\", label = \"Refund orders\")]", "Needs a permission that a role of the user has"),
        of("#[rate_limit]", "#[rate_limit(max = 60, decay = 60)]", "At most so many requests in so many seconds from one address, then 429 with Retry-After"),
        of("#[middleware]", "#[middleware(\"audit\")]", "Runs a middleware that the setup registered with s.middleware(\"audit\", |req, next| next(req)) around a page, endpoint or server function"),
    ])
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn fills_the_pages_in_one_pass() {
        assert_eq!(fill("a __X__ b __Y__ __Z__ _", &[("__X__", "__Y__"), ("__Y__", "2")]), "a __Y__ b 2 __Z__ _");
        assert_eq!(studio_page(), STUDIO_HTML.replace("__STUDIO_GRAPH_JS__", GRAPH_JS));
        let page = login_page("/_lyn/admin", "A & \"B\"", &Json::from_pairs([("studioUrl", Json::from("</script>'__ADMIN_TITLE__"))]));
        assert!(page.contains(r#""\u003C/script\u003E\u0027__ADMIN_TITLE__""#), "script-safe, and filled once");
        assert!(page.contains("A &amp; &quot;B&quot;") && page.contains(r#""/_lyn/admin""#));
        for (page, names) in [
            (admin_page("/x", "T"), vec!["__BASE_JSON__", "__ADMIN_TITLE__", "__ADMIN_PREFIX__"]),
            (forbidden_page("/x", "T", "why"), vec!["__BASE_JSON__", "__ADMIN_TITLE__", "__REASON__"]),
        ] {
            assert!(names.iter().all(|n| !page.contains(n)), "nothing is left to fill in");
        }
        assert_eq!(script_json(&Json::from("a\"b\\c<>&'\n/")), r#""a\u0022b\\c\u003C\u003E\u0026\u0027\n/""#);
        // (a line of a script could end at these)
        let all = "</script>\u{2028}\u{2029}\0\t\u{7f}é🫖 9007199254740993";
        let json = script_json(&Json::from_pairs([(all, Json::from(all))]));
        assert!(json.is_ascii() || !json.contains(['\u{2028}', '\u{2029}', '<', '\0']), "{json}");
        assert_eq!(Json::parse(&json).unwrap(), Json::from_pairs([(all, Json::from(all))]), "and it is the same JSON");
    }

    #[test]
    fn has_every_text_and_section_of_the_docs() {
        let has = |j: Json, keys: &[&str]| keys.iter().all(|k| j.get(k).and_then(Json::as_str).is_some_and(|s| !s.is_empty())) && j.as_object().unwrap().len() == keys.len();
        assert!(has(studio_text(), &["envEmpty", "cacheEmpty", "servicesEmpty", "rpcPlaceholder", "middlewareEmpty", "accountsEmpty", "dbNotConnected", "queueEmpty", "queueProgressEmpty", "liveEmpty", "liveEventsEmpty", "schedulesEmpty", "schedulesNote", "mailEmpty", "crudAuthLabel", "bundlePlaceholder"]));
        assert!(has(admin_text(), &["emptyTitle", "emptyIntro", "emptyCode", "discoveryAttribute", "discoveryRegistered", "groupSnippet", "permissionAttr", "rbacDbWarn", "rbacNoPermissions"]));
        let docs = admin_docs();
        let ids: Vec<&str> = docs.as_array().unwrap().iter().filter_map(|s| s.get("id")?.as_str()).collect();
        assert_eq!(ids, ["quickstart", "discovery", "attributes", "groups", "types", "fields", "csv", "rbac", "security"]);
        for s in docs.as_array().unwrap() {
            assert!(["label", "icon", "keywords", "html"].iter().all(|k| s.get(k).and_then(Json::as_str).is_some_and(|t| !t.is_empty())), "{:?}", s.get("id"));
        }
    }
}
