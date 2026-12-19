//! An app with users in its database (`tests/accounts_app`): sign-in that outlasts a restart, middlewares of single
//! functions, contexts from the setup, layouts of folders, and typed values of the address.
#![cfg(feature = "sqlite")]

mod common;
use common::Server;

const APP: &str = "tests/accounts_app";
const SECRET: &str = "0123456789abcdef0123456789abcdef";

/// A server with a database of its own, which is there for the next one with the same name.
fn start(db: &str, more: &[(&str, &str)]) -> Server {
    let path = format!("{}/{db}", env!("CARGO_TARGET_TMPDIR"));
    let mut env = vec![("APP_SECRET", SECRET), ("DB_PATH", path.as_str())];
    env.extend(more);
    Server::start(APP, &env)
}

fn fresh(db: &str) {
    for end in ["", "-wal", "-shm"] {
        let _ = std::fs::remove_file(format!("{}/{db}{end}", env!("CARGO_TARGET_TMPDIR")));
    }
}

/// Calls a server function: its status, its answer, and the cookie that came with it.
fn call(s: &Server, f: &str, args: &str, cookie: &str) -> (u16, String, Option<String>) {
    let c = format!("Cookie: {cookie}");
    let mut h = vec!["Content-Type: application/json", "X-Lyn-Rpc: 1"];
    if !cookie.is_empty() {
        h.push(&c);
    }
    let (status, head, body) = s.ask("POST", "/_lyn/rpc", &h, &format!(r#"{{"fn":"{f}","args":{args}}}"#));
    (status, body, cookie_of(&head))
}

fn cookie_of(head: &str) -> Option<String> {
    head.lines().find_map(|l| l.strip_prefix("Set-Cookie: ")).map(|c| c.split(';').next().unwrap().to_string())
}

fn page(s: &Server, path: &str, cookie: &str) -> (u16, String, String) {
    s.ask("GET", path, &[&format!("Cookie: {cookie}")], "")
}

#[test]
fn users_sign_in_and_stay_signed_in() {
    fresh("users.db");
    let s = start("users.db", &[]);
    for (mail, name) in [("ann@example.com", "Ann"), ("bob@example.com", "Bob")] {
        let (status, body, cookie) = call(&s, "join", &format!(r#"["{mail}","{name}","correct horse"]"#), "");
        assert_eq!((status, cookie.is_none()), (200, true), "{body}");
        assert!(!body.contains("pbkdf2") && !body.contains("hash"), "{body}");
    }
    let (status, body, _) = call(&s, "join", r#"["ANN@example.com","Other","correct horse"]"#, "");
    assert!(status == 422 && body.contains("There is an account with this address already"), "{status} {body}");

    // Wrong, then right: from a server function, whose answer has the cookie
    let (status, _, cookie) = call(&s, "enter", r#"["ann@example.com","wrong horse"]"#, "");
    assert_eq!((status, cookie), (401, None));
    let (status, body, cookie) = call(&s, "enter", r#"["ann@example.com","correct horse"]"#, "");
    let ann = cookie.expect("a session cookie");
    assert_eq!(status, 200, "{body}");
    assert!(page(&s, "/team", &ann).2.contains("Signed in: Ann"));
    // and from a form
    let (status, head, _) = s.ask("POST", "/login", &["Content-Type: application/x-www-form-urlencoded"], "email=bob%40example.com&password=correct+horse");
    let bob = cookie_of(&head).expect("a session cookie");
    assert_eq!(status, 303, "{head}");
    assert!(head.contains("HttpOnly") && head.contains("SameSite=Lax"), "{head}");

    // The database has no cookie that could be used
    let db = lyn::db::Connection::open_sqlite(&format!("{}/users.db", env!("CARGO_TARGET_TMPDIR")), true).unwrap();
    let kept = db.query("SELECT * FROM _lyn_sessions", &[]).unwrap();
    let id = ann.split_once('=').unwrap().1;
    assert!(kept.len() >= 2 && !format!("{kept:?}").contains(id) && !format!("{kept:?}").contains(id.split('.').next().unwrap()), "{kept:?}");

    drop(s);
    let s = start("users.db", &[]);
    assert!(call(&s, "who_am_i", "[]", &ann).1.contains("\"1\"") && call(&s, "who_am_i", "[]", &bob).1.contains("\"2\""));
    let (_, notes, _) = call(&s, "add_note", r#"["Buy tea"]"#, &bob);
    assert!(notes.contains("Buy tea") && notes.contains("Bob") && !notes.contains("password"), "{notes}");

    // Signed out is signed out, for who kept the cookie as well
    assert_eq!(call(&s, "leave", "[]", &ann).0, 200);
    assert!(call(&s, "who_am_i", "[]", &ann).1.contains("null"));
    assert_eq!(call(&s, "add_note", r#"["x"]"#, &ann).0, 401);
    assert!(call(&s, "who_am_i", "[]", &bob).1.contains("\"2\""));
    // A cookie signed with another secret is nobody's
    drop(s);
    let s = start("users.db", &[("APP_SECRET", "another-secret-another-secret-00")]);
    assert!(call(&s, "who_am_i", "[]", "lyn_session=made-up").1.contains("null"));
}

#[test]
fn middlewares_of_single_functions() {
    fresh("mw.db");
    let s = start("mw.db", &[]);
    for (mail, name) in [("ann@example.com", "Ann"), ("bob@example.com", "Bob")] {
        call(&s, "join", &format!(r#"["{mail}","{name}","correct horse"]"#), "");
    }
    let enter = |mail: &str| call(&s, "enter", &format!(r#"["{mail}","correct horse"]"#), "").2.unwrap();
    let (ann, bob) = (enter("ann@example.com"), enter("bob@example.com"));

    // Server functions: the guard first, then the middleware, which knows the user and can change the request
    assert!(call(&s, "team_secret", "[]", &ann).1.contains("stamped for 1"));
    let (status, body, _) = call(&s, "team_secret", "[]", &bob);
    assert!(status == 403 && body.contains("Only for the team"), "{status} {body}");
    assert_eq!(call(&s, "team_secret", "[]", "").0, 401);
    // One that panics lets nobody through, and says nothing
    let (status, body, _) = call(&s, "breaks", "[]", &ann);
    assert!(status == 500 && !body.contains("a middleware of the app"), "{status} {body}");
    // In a batch as well
    let batch = |cookie: &str| s.ask("POST", "/_lyn/rpc", &["Content-Type: application/json", "X-Lyn-Rpc: 1", &format!("Cookie: {cookie}")], r#"{"batch":[{"fn":"team_secret","args":[]},{"fn":"who_am_i","args":[]}]}"#).2;
    assert!(batch(&ann).contains("stamped for 1") && !batch(&bob).contains("stamped for"));

    // Pages and endpoints
    assert_eq!((page(&s, "/team", &ann).0, page(&s, "/team", &bob).0), (200, 403));
    let (status, head, _) = page(&s, "/team", "");
    assert!(status == 302 && head.contains("Location: /login"), "{head}");
    assert_eq!((page(&s, "/api/team", &ann).0, page(&s, "/api/team", &bob).0, page(&s, "/api/team", "").0), (200, 403, 403));
    assert!(page(&s, "/api/plan", "").1.contains("X-Stamp: yes"));

    // The channel of a function is for whom the function is for
    let live = |cookie: &str| page(&s, "/_lyn/live?channels=team-news", cookie).0;
    assert_eq!((live(&ann), live(&bob), live("")), (200, 403, 403));

    // Around everything
    for path in ["/", "/login", "/api/plan"] {
        let (status, _, body) = s.ask("GET", path, &["X-Closed: 1"], "");
        assert!(status == 503 && body.contains("Closed for today"), "{path} {status}");
    }
    let (status, body) = s.rpc("who_am_i", "[]", &["X-Closed: 1"]);
    assert!(status == 503 && !body.contains("result"), "{status} {body}");
}

#[test]
fn layouts_contexts_and_the_address() {
    fresh("pages.db");
    let s = start("pages.db", &[]);
    let at = |t: &str, what: &str| t.find(what).unwrap_or_else(|| panic!("no {what} in\n{t}"));

    // A folder's layout is inside the one above it, and the browser is told their names
    let (_, t) = s.get("/team/plans/list?page=4&per=x&all=1&word=tea%3Cb%3E");
    assert!(at(&t, r#"class="all""#) < at(&t, r#"class="team""#) && at(&t, r#"class="team""#) < at(&t, r#"class="plans""#));
    assert!(t.contains(r#"<meta name="lyn-layouts" content="Layout,TeamLayout,PlansLayout">"#), "{t}");
    for l in ["Layout", "TeamLayout", "PlansLayout"] {
        assert_eq!(t.matches(&format!(r#"<lyn-slot data-pe-slot="{l}">"#)).count(), 1, "{l}");
    }
    assert!(t.contains("<title>The team</title>"), "{t}");
    // Typed values: what doesn't fit is the other value, and text is escaped
    assert!(t.contains("page 5 of 10, all, tea&lt;b&gt;"), "{t}");
    // No two islands have one id
    let ids: Vec<&str> = t.split("data-pe-id=\"").skip(1).map(|x| x.split('"').next().unwrap()).collect();
    let mut once = ids.clone();
    once.sort();
    once.dedup();
    assert!(once.len() == ids.len() && ids.len() >= 4, "{ids:?}");
    // What a lower layout needs comes with the page, for a visitor who arrives from one without it
    let (runtime, components) = t.split_once("<script data-lyn-components>").unwrap();
    assert!(components.contains("TeamLayout") && !runtime.split("<script data-lyn-runtime>").nth(1).unwrap().contains("TeamLayout"));

    let (_, t) = s.get("/login");
    assert!(t.contains(r#"content="Layout""#) && !t.contains("class=\"team\"") && t.contains("<title>Accounts</title>"));
    let (status, t) = s.get("/team/nowhere");
    assert!(status == 404 && t.contains("Nothing here") && t.contains("class=\"all\"") && !t.contains("class=\"team\""));

    // Contexts of the setup: a first value for each visitor, the same in all components
    let (_, _, t) = page(&s, "/team/plans/list", "theme=dark");
    assert_eq!(t.matches(r#"class="theme""#).count(), 2);
    assert!(!t.contains("light") && s.get("/login").1.contains("light"));
    assert!(call(&s, "plan", "[]", "").1.contains("the free plan") && s.get("/api/plan").1.contains("the free plan"));
    // One for the server never becomes one of the browser
    let (status, t) = s.get("/plan");
    assert!(status == 500 && !t.contains("the free plan"), "{status} {t}");

    assert!(s.get("/files/a/b%20c.txt").1.contains("The file a/b c.txt"));
    assert_eq!((s.get("/files").0, s.get("/files/a/%2e%2e/b").0), (404, 404));
}

#[test]
fn a_middleware_that_nobody_made_keeps_the_app_from_starting() {
    let src = "#[middleware(\"nowhere\")]\npub fn Index() -> Node { return (<p/>); }\n";
    let dir = std::path::Path::new(env!("CARGO_TARGET_TMPDIR")).join("no_middleware");
    std::fs::create_dir_all(dir.join("ui/pages")).unwrap();
    std::fs::write(dir.join("ui/pages/index.lynrs"), src).unwrap();
    std::fs::write(dir.join("lyn.json"), "{}").unwrap();
    let exe = lyn::native::run::Builder::new(&dir, false).and_then(|b| b.build(&lyn::compiler::LynConfig::load(&dir))).unwrap();
    let done = std::process::Command::new(exe).current_dir(&dir).args(["--port", "0"]).output().unwrap();
    let said = String::from_utf8_lossy(&done.stderr);
    assert!(!done.status.success() && said.contains("ui/pages/index.lynrs: Index has #[middleware(\"nowhere\")]"), "{said}");
}
