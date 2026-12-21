//! What an app's server does around the app's own code (`tests/server_app`): proxies, cookies, guards, the Admin Console,
//! Studio, jobs, and the command that builds and runs it.



mod common;
use common::Server;

const APP: &str = "tests/server_app";
const JSON: &str = "Content-Type: application/json";

fn from(ip: &str) -> String {
    format!("X-Forwarded-For: {ip}")
}

/// Behind a proxy that the app trusts, each visitor has their own count of attempts to sign in to the Console.
#[test]
fn the_console_counts_attempts_by_visitor() {
    let attempt = |s: &Server, ip: &str| s.ask("POST", "/_lyn/admin/api/login", &["X-Lyn-Admin: 1", JSON, &from(ip)], r#"{"password":"guess"}"#).0;
    let s = Server::start(APP, &[("LYN_ADMIN_PASSWORD", "open sesame"), ("LYN_TRUSTED_PROXIES", "127.0.0.0/8")]);
    for _ in 0..10 {
        assert_eq!(attempt(&s, "203.0.113.1"), 401);
    }
    assert_eq!((attempt(&s, "203.0.113.1"), attempt(&s, "203.0.113.2")), (429, 401));
    // Nobody else's word is taken for it
    let s = Server::start(APP, &[("LYN_ADMIN_PASSWORD", "open sesame")]);
    for n in 0..10 {
        assert_eq!(attempt(&s, &format!("203.0.113.{n}")), 401);
    }
    assert_eq!(attempt(&s, "203.0.113.99"), 429);
}

#[test]
fn cookies_of_server_functions_are_secure_over_https() {
    let cookie = |env: &[(&str, &str)], more: &[&str]| {
        let mut h = vec![JSON, "X-Lyn-Rpc: 1"];
        h.extend(more);
        let (status, head, body) = Server::start(APP, env).ask("POST", "/_lyn/rpc", &h, r#"{"fn":"choose","args":["dark"]}"#);
        assert_eq!(status, 200, "{body}");
        head.lines().find(|l| l.starts_with("Set-Cookie: theme=dark")).unwrap().contains("; Secure")
    };
    let https = "X-Forwarded-Proto: https";
    assert!(!cookie(&[], &[]));
    assert!(!cookie(&[], &[https]), "anyone can say so");
    assert!(cookie(&[("LYN_TRUSTED_PROXIES", "127.0.0.1")], &[https]));
    assert!(cookie(&[("LYN_ENV", "production"), ("APP_SECRET", "0123456789abcdef0123456789abcdef")], &[]));
}

/// `s.user` says who is asking, and everything goes by it: the app's own code, and who may follow a job.
#[test]
fn the_app_and_its_channels_know_the_user() {
    let s = Server::start(APP, &[]);
    let (ann, bob) = ("Cookie: who=ann", "Cookie: who=bob");
    let get = |path: &str, who: &[&str]| { let a = s.ask("GET", path, who, ""); (a.0, a.2) };
    assert_eq!(get("/api/me", &[ann]).1, "ann");
    assert_eq!(get("/api/me", &[]).1, "nobody");
    let follow = |channel: &str, who: &[&str]| get(&format!("/_lyn/live?channels={channel}&since=0"), who).0;
    assert_eq!((follow("job.1", &[ann]), follow("job.1", &[bob]), follow("job.1", &[]), follow("job.2", &[ann])), (200, 403, 403, 403));
}

/// A channel for which the app has a rule is never open, though a component names it.
#[test]
fn a_rule_for_a_channel_counts() {
    let s = Server::start(APP, &[]);
    let follow = |who: &[&str]| s.ask("GET", "/_lyn/live?channels=payroll&since=0", who, "").0;
    assert_eq!((follow(&["Cookie: who=ann"]), follow(&["Cookie: who=bob"]), follow(&[])), (200, 403, 403));
}

fn problems(src: &str) -> String {
    let app = lyn::native::codegen::translate(vec![("ui/pages/a.lynrs".into(), src.into())], "ui/pages");
    app.problems.iter().map(|p| format!("{}:{} {} {}\n", p.file, p.line, p.code, p.message)).collect()
}

/// Functions with one `key` count together; what an attribute asks for works, or is an error.
#[test]
fn rate_limits_with_a_key() {
    let s = Server::start(APP, &[]);
    let ask = |p: &str| s.get(p).0;
    assert_eq!((ask("/api/one"), ask("/api/two"), ask("/api/one"), ask("/api/two"), ask("/api/three")), (200, 200, 200, 429, 200));
    let by = problems("#[route(\"GET\", \"/\")]\n#[rate_limit(max = 3, decay = 60, by = \"email\")]\npub fn a(email: String) -> String { email }");
    assert!(by.starts_with("ui/pages/a.lynrs:3 LYNRS011 #[rate_limit] counts by the visitor's address"), "{by}");
    assert_eq!(problems("#[route(\"GET\", \"/\")]\n#[rate_limit(max = 3, decay = 60, by = \"ip\")]\npub fn a() -> i64 { 1 }"), "");
}

#[test]
fn hidden_functions_are_not_in_the_console() {
    let s = Server::start(APP, &[]);
    let (_, _, schema) = s.ask("GET", "/_lyn/admin/api/schema", &["X-Lyn-Admin: 1"], "");
    assert!(schema.contains("\"seen\"") && !schema.contains("unseen"), "{schema}");
    let invoke = s.ask("POST", "/_lyn/admin/api/invoke", &["X-Lyn-Admin: 1", JSON], r#"{"id":"unseen","args":{}}"#);
    assert_eq!(invoke.0, 404, "{}", invoke.2);
    assert_eq!(s.get("/api/hidden"), (200, "4".into()));
    assert!(problems("#[admin(hidden = true)]\npub fn a() -> i64 { 1 }").contains("LYNRS011 a is hidden from the Admin Console and has no #[route]"));
}

const PRODUCTION: [(&str, &str); 2] = [("LYN_ENV", "production"), ("APP_SECRET", "0123456789abcdef0123456789abcdef")];

/// The status, and the result or the error, of a function of the Admin Console.
fn invoke(s: &Server, id: &str, who: &str) -> (u16, String) {
    let (status, _, body) = s.ask("POST", "/_lyn/admin/api/invoke", &["X-Lyn-Admin: 1", JSON, who], &format!(r#"{{"id":"{id}","args":{{}}}}"#));
    (status, body)
}

/// An app says itself who may use the Console, by a rule, by a permission, or with a sign-in of its own.
#[test]
fn the_app_says_who_may_use_the_console() {
    for how in ["guard", "ability", "login"] {
        let s = Server::start(APP, &[PRODUCTION[0], PRODUCTION[1], ("CONSOLE", how)]);
        let login = |name: &str, password: &str| s.ask("POST", "/_lyn/admin/api/login", &["X-Lyn-Admin: 1", JSON], &format!(r#"{{"email":"{name}","password":"{password}"}}"#));
        let ann = if how == "login" {
            assert_eq!((login("ann", "guess").0, login("bob", "tea").0), (401, 401));
            let (status, head, _) = login("ann", "tea");
            assert_eq!(status, 200);
            let cookie = head.lines().find_map(|l| l.strip_prefix("Set-Cookie: ")).unwrap().split(';').next().unwrap();
            format!("Cookie: {cookie}")
        } else {
            assert_eq!(login("ann", "tea").0, 401);
            "Cookie: who=ann".into()
        };
        assert_eq!(invoke(&s, "admin_me", &ann), (200, r#"{"ok":true,"data":"ann"}"#.into()), "{how}");
        assert_eq!(invoke(&s, "admin_orders", &ann).1, r#"{"ok":true,"data":12}"#, "{how}: an ability is the user's permission");
        assert_eq!(invoke(&s, "admin_refund", &ann).1, r#"{"ok":true,"data":13}"#, "{how}");
        assert_eq!(invoke(&s, "admin_payroll", &ann).0, 403, "{how}");
        for who in ["Cookie: who=bob", "Cookie: x=y"] {
            assert_eq!(invoke(&s, "admin_me", who).0, 401, "{how} {who}");
        }
    }
}

/// Where the app's accounts are known to the Console, having one doesn't let anybody in.
#[test]
fn an_account_of_the_app_is_not_an_admin() {
    let s = Server::start(APP, &[PRODUCTION[0], PRODUCTION[1], ("CONSOLE", "accounts")]);
    let (status, _, body) = s.ask("POST", "/_lyn/admin/api/login", &["X-Lyn-Admin: 1", JSON], r#"{"email":"bob@example.com","password":"coffee"}"#);
    assert_eq!(status, 401, "{body}");
}

fn lynrs(args: &[&str]) -> (u8, String) {
    let args: Vec<String> = std::iter::once("lynrs").chain(args.iter().copied()).map(str::to_string).collect();
    let mut out = Vec::new();
    let code = lyn::cli::run(&args, &mut out);
    (code, String::from_utf8(out).unwrap())
}

/// An empty folder of a test.
fn folder(name: &str) -> std::path::PathBuf {
    let dir = std::path::Path::new(env!("CARGO_TARGET_TMPDIR")).join(name);
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).unwrap();
    dir
}

/// A comma too many in lyn.json is an error with its place, not an app without its setup.
#[test]
fn a_broken_lyn_json_stops_everything() {
    let dir = folder("broken");
    let at = dir.to_string_lossy().into_owned();
    std::fs::create_dir_all(dir.join("ui/pages")).unwrap();
    std::fs::write(dir.join("ui/pages/index.lynrs"), "pub fn Index() -> Node { return (<p>hello</p>); }").unwrap();
    std::fs::write(dir.join("lyn.json"), "{\n  \"bootstrap\": \"setup.rs\",\n}\n").unwrap();
    for command in ["check", "list", "build", "cache", "split:plan", "migrate"] {
        let (code, says) = lynrs(&[command, &at]);
        assert!(code == 1 && says.contains("lyn.json:2:26") && says.contains("no comma before }"), "{command}: {code} {says}");
    }
    let (code, says) = lynrs(&["check", &format!("{at}/ui/pages/index.lynrs")]);
    assert!(code == 1 && says.contains("lyn.json:2"), "{says}");
    // Also the built program, which reads it on the server
    let (_, exe) = common::program(APP);
    let done = std::process::Command::new(exe).current_dir(&dir).args(["--port", "1"]).output().unwrap();
    let says = String::from_utf8_lossy(&done.stderr);
    assert!(!done.status.success() && says.contains("the app doesn't start: lyn.json:2:26"), "{says}");
}

/// Without users of its own, an app has one, who may do everything, also when its roles are in a database.
#[test]
#[cfg(feature = "sqlite")]
fn the_one_user_may_do_everything() {
    let s = Server::start(APP, &[("ROLES", "database")]);
    assert_eq!(invoke(&s, "admin_refund", "X: y").1, r#"{"ok":true,"data":13}"#);
}

/// The names a page reads of a value: `it.title` for "it".
fn reads(page: &str, of: &str) -> std::collections::BTreeSet<String> {
    let mut out = std::collections::BTreeSet::new();
    for (i, m) in page.match_indices(&format!("{of}.")) {
        let before = page[..i].chars().next_back().unwrap_or(' ');
        let name: String = page[i + m.len()..].chars().take_while(|c| c.is_alphanumeric() || *c == '_').collect();
        let after = page[i + m.len() + name.len()..].chars().next().unwrap_or(' ');
        if !before.is_alphanumeric() && !matches!(before, '_' | '.' | '$') && after != '(' && !name.is_empty() {
            out.insert(name);
        }
    }
    out
}

/// The Console's page gets every value it reads, and its functions run as their options say.
#[test]
fn the_consoles_page_gets_what_it_reads() {
    let s = Server::start(APP, &[]);
    let get = |p: &str| lyn::Json::parse(&s.ask("GET", &format!("/_lyn/admin/api/{p}"), &["X-Lyn-Admin: 1"], "").2).unwrap();
    let (_, page) = s.get("/_lyn/admin");
    let schema = get("schema");
    let has = |v: &lyn::Json, name: &str, but: &[&str]| {
        for field in reads(&page, name).iter().filter(|f| !but.contains(&f.as_str())) {
            assert!(v.get(field).is_some(), "the page reads {name}.{field}, and gets {}", v.to_json_string());
        }
    };
    let find = |id: &str| schema["items"].as_array().unwrap().iter().find(|i| i["id"].as_str() == Some(id)).unwrap_or_else(|| panic!("{id}")).clone();
    has(&schema, "schema", &["error"]);
    has(&schema["counts"], "counts", &[]);
    let item = find("admin_change");
    has(&item, "it", &["hasUpload", "placeholders"]);
    assert_eq!((item["title"].as_str(), item["description"].as_str(), item["submitLabel"].as_str()), (Some("Admin change"), Some("Changes a thing."), Some("Run")));
    // What changes something waits for its button, whatever its options say; so does what must be told something
    assert_eq!((item["autoLoad"].as_bool(), find("admin_list")["autoLoad"].as_bool(), find("admin_find")["autoLoad"].as_bool()), (Some(false), Some(true), Some(false)));
    let fields: Vec<String> = item["params"].as_array().unwrap().iter().map(|p| format!("{} {} {} {}", p["name"].to_string_value(), p["value"].to_string_value(), p["input"].to_string_value(), p["required"].to_string_value())).collect();
    assert_eq!(fields, ["id int number true", "size string select true", "note string textarea false", "sure bool checkbox false", "more json json true"]);
    assert_eq!(item["params"][1]["options"][1]["value"].as_str(), Some("ExtraLarge"));
    assert_eq!(find("admin_import")["params"].as_array().unwrap().iter().map(|p| p["csv"].as_bool().unwrap()).collect::<Vec<_>>(), [false, true]);
    // The button of the sign-in page is wired to something
    assert!(s.get("/_lyn/admin/login").1.contains("data-dev-id=\"admin@localhost\""));

    // Access Control: a role, a group, and what they give
    let send = |method: &str, what: &str, body: &str| {
        let (status, _, b) = s.ask(method, &format!("/_lyn/admin/api/rbac/{what}"), &["X-Lyn-Admin: 1", JSON], body);
        (status, lyn::Json::parse(&b).unwrap())
    };
    let (_, made) = send("POST", "roles", r#"{"name":"Support","permissions":["orders.*"]}"#);
    let role = made["role"]["id"].as_i64().unwrap();
    let (_, saved) = send("POST", "roles", &format!(r#"{{"id":{role},"name":"Help","permissions":["orders.see"]}}"#));
    assert_eq!((saved["role"]["name"].as_str(), saved["role"]["permissionCount"].as_i64()), (Some("Help"), Some(1)));
    let (_, group) = send("POST", "groups", &format!(r#"{{"name":"Staff","roleIds":[{role}],"memberIds":["7","8"]}}"#));
    let id = group["group"]["id"].as_i64().unwrap();
    assert_eq!(group["group"]["effectivePermissions"].to_json_string(), r#"["orders.see"]"#);
    send("POST", "groups", &format!(r#"{{"id":{id},"memberIds":["7"]}}"#));
    let state = get("rbac");
    has(&state["roles"][0], "r", &["slug2", "length", "color", "sources"]);
    has(&state["groups"][0], "g", &["count", "order", "icon"]);
    let may = |user: &str| get(&format!("rbac/inspect?userId={user}&check=orders.see"))["check"]["allowed"].as_bool();
    assert_eq!((may("7"), may("8")), (Some(true), Some(false)));
    assert_eq!(send("POST", "roles", r#"{"name":"Help two","slug":"support"}"#).0, 400);
    // A Permission Object of the code stays, one made here can go
    send("POST", "permissions", r#"{"key":"reports.view","category":"Reports"}"#);
    assert_eq!((send("DELETE", "permissions", r#"{"key":"reports.view"}"#).0, send("DELETE", "permissions", r#"{"key":"orders.see"}"#).0), (200, 400));
}

/// Studio's page gets every value it reads, and shows what guards a function.
#[test]
#[cfg(feature = "sqlite")]
fn studios_page_gets_what_it_reads() {
    let s = Server::start(APP, &[]);
    let send = |method: &str, p: &str, body: &str| {
        let (status, _, b) = s.ask(method, &format!("/_lyn/studio/api/{p}"), &["X-Lyn-Studio: 1", JSON], body);
        (status, lyn::Json::parse(&b).unwrap())
    };
    let get = |p: &str| send("GET", p, "").1;
    let (_, page) = s.get("/_lyn/studio");
    // (the component graph's view is the same file in every port, and reads its own data: see studio_draws_the_component_graph)
    let page = page.split("// Lyn Studio: the component graph.").next().unwrap().to_string();
    let has = |v: &lyn::Json, name: &str, but: &[&str]| {
        let read = reads(&page, name);
        assert!(!read.is_empty(), "the page has no {name}");
        for field in read.iter().filter(|f| !but.contains(&f.as_str())) {
            assert!(v.get(field).is_some(), "the page reads {name}.{field}, and gets {}", v.to_json_string());
        }
    };
    assert_eq!(s.get("/api/notes").1, "2");
    send("POST", "queue/work", "{}");

    has(&get("overview"), "ov", &[]);
    let routes = get("routes");
    let all = routes["functions"].as_array().unwrap();
    all.iter().for_each(|f| has(f, "fn", &[]));
    let is = |name: &str| { let f = all.iter().find(|f| f["name"].as_str() == Some(name)).unwrap(); (f["open"].as_bool().unwrap(), f["guards"].to_json_string()) };
    assert_eq!(is("secret"), (false, r#"["auth"]"#.into()));
    assert_eq!(is("one"), (true, r#"["rate_limit(3 in 60 s)"]"#.into()));
    assert_eq!(is("admin_orders"), (false, r#"["ability \"orders.see\""]"#.into()));
    let tables = get("db/tables");
    // (and the table of the live events)
    assert!(tables["tables"].to_json_string().contains(r#"{"name":"notes","rows":2,"columns":["id","text"]}"#), "{}", tables["tables"].to_json_string());
    has(&tables["tables"][0], "tb", &[]);
    assert_eq!(get("db/rows?table=notes&limit=1").to_json_string(), r#"{"table":"notes","columns":["id","text"],"total":2,"rows":[{"id":1,"text":"tea"}]}"#);
    has(&get("migrations"), "m", &["error"]);
    let jobs = get("queue");
    has(&jobs, "q", &["sql", "rows", "durationMs"]);
    has(&jobs["stats"], "st", &[]);
    has(&jobs["jobs"][0], "j", &[]);
    assert_eq!((jobs["jobs"][0]["status"].as_str(), jobs["jobs"][0]["error"].as_str()), (Some("failed"), Some("No such printer")), "of every queue");
    assert_eq!(send("POST", "queue/retry", r#"{"all":true}"#).1["count"].as_i64(), Some(1));
    let requests = get("profiler");
    let notes = requests["requests"].as_array().unwrap().iter().find(|r| r["path"].as_str() == Some("/api/notes")).unwrap();
    has(notes, "e", &["message"]);
    has(&notes["queries"][0], "q", &["jobs", "stats", "connected"]);
    assert_eq!(notes["queries"].as_array().unwrap().len(), 1);
    has(&get("ui/catalog")["components"][0], "c", &[]);
    assert_eq!(get("diagnostics").to_json_string(), r#"{"files":6,"problems":[]}"#);
    assert_eq!((send("GET", "queue/work", "").0, s.ask("POST", "/_lyn/studio/api/queue/work", &[JSON], "{}").0), (405, 403));
}

/// The Components tab: the shared graph view is in the page, and the API draws the app's pages.
#[test]
fn studio_draws_the_component_graph() {
    let s = Server::start(APP, &[]);
    let (_, page) = s.get("/_lyn/studio");
    assert!(page.contains(r#"data-tab="graph""#), "Studio has the Components tab");
    assert!(page.contains("window.LynGraph = { mount, layout };"), "Studio's page carries the shared graph view");
    let (status, _, body) = s.ask("GET", "/_lyn/studio/api/graph", &[], "");
    assert_eq!(status, 200, "{body}");
    let g = lyn::Json::parse(&body).unwrap();
    let pages: Vec<&str> = g["components"].as_array().unwrap().iter().filter(|c| c["kind"].as_str() == Some("page")).filter_map(|c| c["route"].as_str()).collect();
    assert_eq!(pages, ["/", "/payroll", "/tea/{kind}", "/tea/order"], "by file");
    assert_eq!((g["contexts"].to_json_string(), g["problems"].to_json_string()), ("[]".into(), "[]".into()));
}

#[test]
fn pages_are_found_and_fill_their_forms() {
    let s = Server::start(APP, &[]);
    // A fixed path comes before one with a parameter, whatever the order of the files; parameters are decoded
    assert!(s.get("/tea/green%20tea").1.contains("Kind: green tea"));
    let page = s.get("/tea/order").1;
    let form = page.split("<script").next().unwrap();
    assert!(form.contains(r#"<option value="m" selected>Medium"#) && form.contains(r#"<option value="s">Small"#), "{form}");
    assert!(form.contains(">\n\nLikes &lt;b&gt;</textarea>"), "{form}");
    // HEAD says what GET would, without the body
    let (status, head, body) = s.ask("HEAD", "/tea/order", &[], "");
    let length = head.lines().find_map(|l| l.strip_prefix("Content-Length: ")).unwrap();
    assert_eq!((status, length, body.as_str()), (200, page.len().to_string().as_str(), ""));
}

/// Browsers tell layouts apart by the names of their functions.
#[test]
fn two_layouts_with_one_name_are_an_error() {
    let file = |p: &str, what: &str| (p.to_string(), format!("pub fn {what}(children: Node) -> Node {{ return (<div>{{children}}</div>); }}"));
    let says = |files: Vec<(String, String)>| lyn::native::codegen::translate(files, "ui/pages").problems.iter().map(|p| format!("{} {} {}", p.file, p.code, p.message)).collect::<Vec<_>>();
    assert_eq!(says(vec![file("ui/pages/admin/layout.lynrs", "Admin"), file("ui/pages/layout.lynrs", "All")]), Vec::<String>::new());
    let twice = says(vec![file("ui/pages/admin/layout.lynrs", "Layout"), file("ui/pages/layout.lynrs", "Layout")]);
    assert!(twice.len() == 1 && twice[0].starts_with("ui/pages/layout.lynrs LYNRS010 Layout is also the layout in ui/pages/admin/layout.lynrs"), "{twice:?}");
}

/// `lynrs` in a folder: its exit code, and what it says.
fn run_in(dir: &std::path::Path, args: &[&str], env: &[(&str, &str)]) -> (i32, String) {
    let done = std::process::Command::new(env!("CARGO_BIN_EXE_lynrs")).current_dir(dir).args(args).envs(env.iter().copied()).output().unwrap();
    (done.status.code().unwrap(), String::from_utf8_lossy(&done.stdout).into_owned() + &String::from_utf8_lossy(&done.stderr))
}

/// What makes files leaves those that are there alone, and says when it could not make one.
#[test]
fn commands_keep_the_files_that_are_there() {
    let dir = folder("makes");
    let run = |args: &[&str]| run_in(&dir, args, &[]);
    assert_eq!(run(&["ui:export", "Modal", "modal.lyn-ui.json"]).0, 0);
    for (args, file) in [
        (vec!["make", "components/price"], "ui/components/price.lynrs"),
        (vec!["make:crud", "product"], "ui/pages/product.lynrs"),
        (vec!["ui:add", "Pagination"], "ui/components/Pagination.lynrs"),
        (vec!["ui:install", "modal.lyn-ui.json"], "ui/components/Modal.lynrs"),
    ] {
        let (code, says) = run(&args);
        assert_eq!(code, 0, "{says}");
        let made = std::fs::read_to_string(dir.join(file)).unwrap();
        std::fs::write(dir.join(file), "mine").unwrap();
        let (code, says) = run(&args);
        assert!(code == 1 && says.contains("is already there"), "{args:?}: {code} {says}");
        assert_eq!(std::fs::read_to_string(dir.join(file)).unwrap(), "mine");
        assert_eq!(run(&[&args[..], &["--force"]].concat()).0, 0);
        assert_eq!(std::fs::read_to_string(dir.join(file)).unwrap(), made);
    }
    assert!(std::fs::read_to_string(dir.join("ui/components/price.lynrs")).unwrap().starts_with("pub fn Price()"));
    assert_eq!(run(&["check"]).0, 0, "{}", run(&["check"]).1);
    for args in [["make", "../outside"], ["make", "a-b"], ["make:migration", "a b"], ["make:migration", "x/y"]] {
        assert!(run(&args).1.contains("can't be a name"), "{args:?}");
    }
}

#[test]
fn check_wants_something_to_check() {
    let dir = folder("nothing");
    assert!(matches!(run_in(&dir, &["check", "nowhere"], &[]), (1, s) if s.contains("there is no nowhere")));
    assert!(matches!(run_in(&dir, &["check"], &[]), (1, s) if s.contains("there are no .lynrs files")));
}

#[test]
fn list_has_the_endpoints() {
    let (_, says) = lynrs(&["list", APP]);
    assert!(says.contains("Endpoints (7):\n  GET    /api/one                 -> one (ui/pages/limits.lynrs)"), "{says}");
    assert!(lynrs(&["list", APP, "--json"]).1.contains(r#"{"method":"GET","path":"/api/one","function":"one","file":"ui/pages/limits.lynrs"}"#));
}

/// The app that runs is the one that was built, wherever Cargo puts it; with --no-hot it is built once.
#[test]
fn the_app_that_was_built_runs() {
    let dir = folder("built");
    let page = |text: &str| std::fs::write(dir.join("ui/pages/index.lynrs"), format!("pub fn Index() -> Node {{ return (<p>{text}</p>); }}")).unwrap();
    std::fs::create_dir_all(dir.join("ui/pages")).unwrap();
    std::fs::write(dir.join("lyn.json"), r#"{"bootstrap": "setup.rs"}"#).unwrap();
    let setup = |line: &str| std::fs::write(dir.join("setup.rs"), format!("pub fn setup(s: &mut lyn::Setup) -> Result<(), String> {{ {line} s.schedule.call(\"first\", \"* * * * *\", false, || Ok(()))?; Ok(()) }}")).unwrap();
    page("one");
    setup("");
    let version = std::process::Command::new("rustc").arg("-vV").output().unwrap();
    let host = String::from_utf8_lossy(&version.stdout).lines().find_map(|l| l.strip_prefix("host: ").map(str::to_string)).unwrap();
    let env = [("CARGO_BUILD_TARGET", host.as_str())];
    let (code, says) = run_in(&dir, &["schedule:list"], &env);
    assert!(code == 0 && says.contains("first"), "{says}");
    setup(r#"s.schedule.call("second", "* * * * *", false, || Ok(()))?;"#);
    assert!(run_in(&dir, &["schedule:list"], &env).1.contains("second"));

    let port = common::free_port();
    let mut serve = std::process::Command::new(env!("CARGO_BIN_EXE_lynrs"));
    let mut s = Server::wait_for(serve.current_dir(&dir).args(["serve", "--no-hot", "--port", &port.to_string()]).envs(env), port).unwrap();
    assert!(s.get("/").1.contains("<p>one</p>"));
    page("{");
    std::thread::sleep(std::time::Duration::from_millis(1500));
    assert!(s.runs());
    let after = s.get("/");
    assert!(after.0 == 200 && after.1.contains("<p>one</p>"), "{after:?}");
}
