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

const KEY: &str = "a-key-for-the-calls-between-processes";

/// A part of the app in a process of its own: it answers the signed calls of the other one, for who that one let in.
#[test]
fn a_service_answers_only_the_app() {
    fresh("split.db");
    let part = start("split.db", &[("LYN_SERVICE", "reports"), ("INTERNAL_SERVICE_KEY", KEY)]);
    let nodes = format!("reports=http://127.0.0.1:{}", part.port);
    let s = start("split.db", &[("LYN_SPLIT_SERVICES", &nodes), ("INTERNAL_SERVICE_KEY", KEY)]);
    let mut who = Vec::new();
    for (mail, name) in [("ann@example.com", "Ann"), ("bob@example.com", "Bob")] {
        assert_eq!(call(&s, "join", &format!(r#"["{mail}","{name}","correct horse"]"#), "").0, 200);
        who.push(call(&s, "enter", &format!(r#"["{mail}","correct horse"]"#), "").2.expect("a session cookie"));
    }

    // The app's own guards come first; then the other process does it
    assert_eq!(call(&s, "report", "[2026]", "").0, 401);
    assert_eq!(call(&s, "report", "[2026]", &who[1]).0, 403);
    let (status, body, _) = call(&s, "report", "[2026]", &who[0]);
    assert!(status == 200 && body.contains(&format!("\"{} for 1 at 127.0.0.1, cookie: false", part.id())), "{body}");
    let (status, body, _) = call(&s, "report", "[2027]", &who[0]);
    assert!(status == 422 && body.contains("That year isn't over") && body.contains(r#""field":"year""#), "{body}");

    // Nobody else gets in: not with a session, not for a page, the Console, Studio or a file
    for cookie in ["", &who[0]] {
        let (status, body, _) = call(&part, "report", "[2026]", cookie);
        assert!(status == 401 && body.contains("signed calls only"), "{status} {body}");
    }
    for path in ["/", "/team", "/_lyn/admin", "/_lyn/studio", "/_lyn/hmr", "/_lyn/live?channels=team-news", "/_lyn/lyn.js"] {
        assert_eq!(part.get(path).0, 401, "{path}");
    }
    assert_eq!(part.get("/_lyn/health").0, 200);
    // A signature counts once, and only for its call; a function of another part isn't there
    let sign = |service: &str, body: &str| lyn::service::ServiceAuth::new(KEY).unwrap().sign("gateway", service, "POST", "/_lyn/rpc", body.as_bytes(), "203.0.113.9", Some("2")).unwrap();
    let ask = |token: &str, body: &str| {
        let t = format!("X-Lyn-Service-Auth: {token}");
        let (status, _, said) = part.ask("POST", "/_lyn/rpc", &["Content-Type: application/json", "X-Lyn-Rpc: 1", "X-Forwarded-For: 198.51.100.1", &t], body);
        (status, said)
    };
    let body = r#"{"fn":"report","args":[2026]}"#;
    let token = sign("reports", body);
    let (status, said) = ask(&token, body);
    assert!(status == 200 && said.contains("for 2 at 203.0.113.9"), "{status} {said}");
    assert_eq!(ask(&token, body).0, 401);
    assert_eq!(ask(&sign("other", body), body).0, 401);
    assert_eq!(ask(&sign("reports", body), r#"{"fn":"report","args":[2025]}"#).0, 401);
    let other = r#"{"fn":"who_am_i","args":[]}"#;
    assert_eq!(ask(&sign("reports", other), other).0, 404);

    // What happens there is heard here
    let live = |since: i64| lyn::Json::parse(&s.ask("GET", &format!("/_lyn/live?channels=team-news&since={since}"), &[&format!("Cookie: {}", who[0])], "").2).unwrap();
    let before = live(0)["cursor"].as_i64().unwrap();
    assert_eq!(call(&s, "tell", "[false]", "").0, 200);
    assert_eq!(live(before)["events"].as_array().unwrap().len(), 1);

    // When it is gone, the rest goes on
    drop(part);
    let (status, body, _) = call(&s, "report", "[2026]", &who[0]);
    assert!(status == 502 && !body.contains("127.0.0.1"), "{status} {body}");
    assert!(page(&s, "/team", &who[0]).2.contains("Signed in: Ann"));
}

#[test]
fn a_split_app_says_what_is_missing() {
    let (dir, exe) = common::program(APP);
    for (env, says) in [
        (vec![("LYN_SERVICE", "reports")], "INTERNAL_SERVICE_KEY, which is missing"),
        (vec![("LYN_SERVICE", "reports"), ("INTERNAL_SERVICE_KEY", "short")], "INTERNAL_SERVICE_KEY: Weak secret"),
        (vec![("LYN_SERVICE", "report"), ("INTERNAL_SERVICE_KEY", KEY)], "no function has #[service(\"report\")], which LYN_SERVICE names"),
        (vec![("LYN_SPLIT_SERVICES", "mail=http://127.0.0.1:1"), ("INTERNAL_SERVICE_KEY", KEY)], "which LYN_SPLIT_SERVICES names"),
        (vec![("LYN_SPLIT_SERVICES", "reports=127.0.0.1:1"), ("INTERNAL_SERVICE_KEY", KEY)], "looks like this"),
    ] {
        let db = format!("{}/says.db", env!("CARGO_TARGET_TMPDIR"));
        let port = common::free_port().to_string();
        let out = std::process::Command::new(exe).current_dir(dir).args(["--port", &port]).env("APP_SECRET", SECRET).env("DB_PATH", db).envs(env).output().unwrap();
        let said = String::from_utf8_lossy(&out.stderr).into_owned();
        assert!(!out.status.success() && said.contains(says), "{said}");
    }
}

/// A stranger on a service's port gets no calls: `lynrs` says that the port is taken, and starts nothing.
#[test]
fn a_taken_port_is_not_a_service() {
    let (dir, _) = common::program(APP);
    // (another program can take the app's own port between the choice and the start: then with another one)
    for _ in 0..5 {
        let port = common::free_ports(1);
        let Ok(_other) = std::net::TcpListener::bind(("127.0.0.1", port + 1)) else { continue };
        let out = std::process::Command::new(env!("CARGO_BIN_EXE_lynrs")).current_dir(dir).args(["serve", "--no-hot", "--split", "--port", &port.to_string()]).env("APP_SECRET", SECRET).output().unwrap();
        let said = format!("{}{}", String::from_utf8_lossy(&out.stdout), String::from_utf8_lossy(&out.stderr));
        assert!(!out.status.success(), "{said}");
        if said.contains(&format!("port {port} is already in use")) {
            continue;
        }
        assert!(said.contains(&format!("port {} is taken", port + 1)), "{said}");
        return;
    }
    panic!("no free port in five tries");
}

/// `lynrs serve --split`: the app, and two processes for the service, all gone with `lynrs`.
#[test]
fn serve_starts_the_services_too() {
    let (dir, _) = common::program("tests/accounts_app");
    fresh("serve.db");
    let path = format!("{}/serve.db", env!("CARGO_TARGET_TMPDIR"));
    // (three ports in a row, which another test may still take first)
    let (port, s) = (0..5).find_map(|_| {
        let port = common::free_ports(2);
        let mut cmd = std::process::Command::new(env!("CARGO_BIN_EXE_lynrs"));
        cmd.current_dir(dir).args(["serve", "--no-hot", "--split", "--replicas", "2", "--port", &port.to_string()]).envs([("APP_SECRET", SECRET), ("DB_PATH", path.as_str())]);
        for k in ["LYN_ENV", "APP_ENV", "INTERNAL_SERVICE_KEY"] {
            cmd.env_remove(k);
        }
        Some((port, Server::wait_for(&mut cmd, port)?))
    }).expect("lynrs starts the app");
    assert_eq!(call(&s, "join", r#"["ann@example.com","Ann","correct horse"]"#, "").0, 200);
    let ann = call(&s, "enter", r#"["ann@example.com","correct horse"]"#, "").2.unwrap();
    let ask = || call(&s, "report", "[2026]", &ann).1;
    let (one, two) = (ask(), ask());
    assert!(one.contains("for 1 at") && two.contains("for 1 at") && one != two && ask() == one, "{one} {two}");
    assert_eq!(call(&s, "report", "[2026]", "").0, 401);

    // The app and its services are for this computer: not for whom a tunnel asks for, in none of the processes
    for p in port..port + 3 {
        for h in ["X-Forwarded-For: 203.0.113.9", "X_Forwarded_For: 203.0.113.9", "Host: evil.test"] {
            for path in ["/_lyn/studio/api/overview", "/_lyn/admin/api/schema"] {
                let mut c = std::net::TcpStream::connect(("127.0.0.1", p)).unwrap();
                let host = if h.starts_with("Host") { "" } else { "Host: localhost\r\n" };
                std::io::Write::write_all(&mut c, format!("GET {path} HTTP/1.1\r\n{host}{h}\r\nX-Lyn-Studio: 1\r\nX-Lyn-Admin: 1\r\n\r\n").as_bytes()).unwrap();
                let answer = std::io::read_to_string(&mut c).unwrap();
                assert!(["401", "403", "404"].contains(&answer.split(' ').nth(1).unwrap_or("")), "port {p}, {path}, {h}: {answer}");
            }
        }
    }

    // One that ends is started again; the call that ended it isn't sent to the other one
    assert_eq!(call(&s, "tell", "[true]", "").0, 502);
    let until = std::time::Instant::now() + std::time::Duration::from_secs(20);
    let both = |p: &u16| std::net::TcpStream::connect(("127.0.0.1", *p)).is_ok();
    std::thread::sleep(std::time::Duration::from_millis(700));
    while !(port..port + 3).all(|p| both(&p)) {
        assert!(std::time::Instant::now() < until, "the service isn't back");
        std::thread::sleep(std::time::Duration::from_millis(50));
    }
    drop(s);
    let until = std::time::Instant::now() + std::time::Duration::from_secs(10);
    while (port..port + 3).any(|p| both(&p)) {
        assert!(std::time::Instant::now() < until, "a process goes on without lynrs");
        std::thread::sleep(std::time::Duration::from_millis(50));
    }
}

/// A page of a table that is there leaves what nobody touched as it is: NULL, spaces, numbers of any size. And it says "saved"
/// of nothing that the database refused.
#[test]
fn a_made_page_keeps_what_was_there() {
    let dir = std::path::Path::new(env!("CARGO_TARGET_TMPDIR")).join("kept");
    let _ = std::fs::remove_dir_all(&dir);
    let run = |args: &[&str]| {
        let mut cmd = std::process::Command::new(env!("CARGO_BIN_EXE_lynrs"));
        for k in ["LYN_ENV", "APP_ENV", "DB_PATH", "APP_KEY", "APP_SECRET", "LYN_ADMIN_PASSWORD", "ADMIN_PASSWORD"] {
            cmd.env_remove(k);
        }
        cmd.args(args);
        cmd
    };
    assert!(run(&["new", dir.to_str().unwrap(), "--api"]).output().unwrap().status.success());
    std::fs::create_dir_all(dir.join("database")).unwrap();
    let db = lyn::db::Connection::open_sqlite(dir.join("database/app.sqlite").to_str().unwrap(), true).unwrap();
    db.exec(
        "CREATE TABLE ids (id INT PRIMARY KEY, a TEXT, big INTEGER); INSERT INTO ids VALUES (9007199254740993, 'x', NULL), (2, 'y', -9007199254740993);
         CREATE TABLE \"to do\" (id INTEGER PRIMARY KEY, name TEXT NOT NULL, n INT);
         CREATE TABLE guests (id INTEGER PRIMARY KEY, name TEXT NOT NULL, phone VARCHAR(20) UNIQUE, note TEXT, age INTEGER, weight REAL, vip BOOLEAN, born DATE, state TEXT NOT NULL DEFAULT 'new', nick TEXT NOT NULL DEFAULT '', seen DATETIME, big BIGINT NOT NULL DEFAULT 0);
         INSERT INTO guests (id, name) VALUES (1, ' Ann ');
         INSERT INTO guests VALUES (9007199254740993, 'Bo', '007', '', 0, 1.5, 0, '2026-01-02', 'old', 'b', 1700000000, 9223372036854775807);
         CREATE TRIGGER no_dan BEFORE INSERT ON guests WHEN NEW.name = 'Dan' BEGIN SELECT RAISE(IGNORE); END;
         CREATE TRIGGER still_dan BEFORE UPDATE ON guests WHEN NEW.name = 'Dan' BEGIN SELECT RAISE(IGNORE); END;
         CREATE TRIGGER stays BEFORE DELETE ON guests WHEN OLD.id = 1 BEGIN SELECT RAISE(IGNORE); END",
    )
    .unwrap();
    let rows = || db.query_json("SELECT * FROM guests ORDER BY id", &[], 9, true).unwrap().0.iter().map(lyn::Json::to_json_string).collect::<Vec<_>>();
    let before = rows();
    for args in [&["make:crud", "guest"][..], &["make:crud", "ids"], &["make:crud", "to do"], &["check", "--full"]] {
        let out = run(args).current_dir(&dir).output().unwrap();
        assert!(out.status.success(), "{}", String::from_utf8_lossy(&out.stdout));
    }
    let port = common::free_port();
    let s = Server::wait_for(run(&["serve", "--no-hot", "--port", &port.to_string()]).current_dir(&dir), port).unwrap();
    s.has("/guest", &["Ann", "<td>0</td>", "<td>1.5</td>", "9223372036854775807", "<td>1700000000</td>"]);
    // A browser would round numbers past 2^53, and change another row
    assert_eq!(s.rpc("save_id", r#"["2","z",""]"#, &[]).1, r#"{"ok":true,"result":[{"id":"9007199254740993","a":"x","big":""},{"id":"2","a":"z","big":""}]}"#);
    assert_eq!(s.rpc("save_id", r#"["","new","-9007199254740995"]"#, &[]).1, r#"{"ok":true,"result":[{"id":"9007199254740994","a":"new","big":"-9007199254740995"},{"id":"9007199254740993","a":"x","big":""},{"id":"2","a":"z","big":""}]}"#);
    assert_eq!(s.rpc("delete_id", r#"["9007199254740994"]"#, &[]).1.matches("\"id\"").count(), 2);
    // Two neighbours that came after the page was made: each is itself, and no number is taken for one of them
    db.exec("INSERT INTO \"to do\" VALUES (9007199254740992, 'a', 9007199254740993), (9007199254740993, 'b', -9007199254740993)").unwrap();
    s.has("/to_do", &["9007199254740993", "-9007199254740993"]);
    let (a, b) = (r#"{"id":"9007199254740992","name":"a","n":"9007199254740993"}"#, r#"{"id":"9007199254740993","name":"B","n":"-9007199254740993"}"#);
    assert_eq!(s.rpc("save_to_do", r#"["9007199254740993","B","-9007199254740993"]"#, &[]), (200, format!(r#"{{"ok":true,"result":[{b},{a}]}}"#)));
    assert_eq!((s.rpc("delete_to_do", "[9007199254740993]", &[]).0, s.rpc("save_to_do", r#"[9007199254740993,"c",""]"#, &[]).0), (422, 422));
    assert_eq!(s.rpc("delete_to_do", r#"["9007199254740993"]"#, &[]), (200, format!(r#"{{"ok":true,"result":[{a}]}}"#)));
    if let Some(js) = common::cases_of_pages("crud-page", &[]).filter(|_| common::has_jsdom()) {
        db.exec("INSERT INTO \"to do\" VALUES (9007199254740993, 'b', -9007199254740993)").unwrap();
        assert_eq!(common::node(&js, &["crud.js", &format!("http://127.0.0.1:{}/to_do", s.port)], &[]), (true, "ok\n".into()));
    }
    let gone = s.rpc("delete_to_do", r#"["9007199254740993"]"#, &[]);
    assert!(gone.0 == 404 && gone.1.contains("It isn't there any more"), "{gone:?}");
    // What the page's form sends of rows that nobody changed
    for args in [r#"["1"," Ann ","","","","",false,"","new","","","0"]"#, r#"["9007199254740993","Bo","007","","0","1.5",false,"2026-01-02","old","b","1700000000","9223372036854775807"]"#] {
        let (status, said) = s.rpc("save_guest", args, &[]);
        assert_eq!(status, 200, "{said}");
    }
    assert_eq!(rows(), before);
    // A new one, a text that is emptied (two may be without a phone), and what must be there
    assert_eq!(s.rpc("save_guest", r#"["","Cy","0123","","","",false,"","new","","","1"]"#, &[]).0, 200);
    for id in ["\"9007199254740993\"", "\"9007199254740994\""] {
        let (status, said) = s.rpc("save_guest", &format!(r#"[{id},"Cy","","","","",true,"","new","","","1"]"#), &[]);
        assert_eq!(status, 200, "{said}");
    }
    let one = db.query_json("SELECT phone, note, age, weight, vip, born, seen, big FROM guests WHERE id > 1 ORDER BY id", &[], 9, true).unwrap().0;
    assert_eq!(one.iter().map(lyn::Json::to_json_string).collect::<Vec<_>>(), [r#"{"phone":null,"note":"","age":null,"weight":null,"vip":1,"born":null,"seen":null,"big":1}"#, r#"{"phone":null,"note":null,"age":null,"weight":null,"vip":1,"born":null,"seen":null,"big":1}"#]);
    for (args, status, why) in [
        (r#"[""," ","","","","",false,"","new","","","1"]"#, 422, "Name is missing"),
        (r#"["","Eve","","","","",false,""," ","","","1"]"#, 422, "State is missing"),
        (r#"["","Eve","","","x","",false,"","new","","","1"]"#, 422, "Age is a whole number"),
        (r#"["","Eve","","","","x",false,"","new","","","1"]"#, 422, "Weight is a number"),
        (r#"["","Dan","","","","",false,"","new","","","1"]"#, 422, "The database didn't take it"),
        (r#"["1","Dan","","","","",false,"","new","","","1"]"#, 404, "can't be changed"),
    ] {
        let r = s.rpc("save_guest", args, &[]);
        assert!(r.0 == status && r.1.contains(why), "{args}: {r:?}");
    }
    let r = s.rpc("delete_guest", r#"["1"]"#, &[]);
    assert!(r.0 == 404 && r.1.contains("can't be deleted"), "{r:?}");
    assert_eq!((s.rpc("delete_guest", r#"["9007199254740993"]"#, &[]).0, rows().len()), (200, 2));
}

/// `lynrs new`, `lynrs make:crud`, `lynrs serve`: a page whose rows are in the database, for who may see it.
#[test]
fn a_made_page_keeps_its_rows() {
    let dir = std::path::Path::new(env!("CARGO_TARGET_TMPDIR")).join("made");
    let _ = std::fs::remove_dir_all(&dir);
    let run = |args: &[&str]| {
        let mut cmd = std::process::Command::new(env!("CARGO_BIN_EXE_lynrs"));
        for k in ["LYN_ENV", "APP_ENV", "DB_PATH", "APP_KEY", "APP_SECRET", "LYN_ADMIN_PASSWORD", "ADMIN_PASSWORD"] {
            cmd.env_remove(k);
        }
        cmd.args(args);
        cmd
    };
    let says = |args: &[&str]| {
        let out = run(args).current_dir(&dir).output().unwrap();
        (out.status.success(), String::from_utf8_lossy(&out.stdout).into_owned())
    };
    assert!(run(&["new", dir.to_str().unwrap(), "--api"]).output().unwrap().status.success());
    for (fields, no) in [("type", "no word of Rust"), ("price:money", "there is no type"), ("a-b", "can't be a name"), ("x:int?", "can be empty"), ("x x:int", "two fields x")] {
        let mut args = vec!["make:crud", "product"];
        args.extend(fields.split(' '));
        let (fine, said) = says(&args);
        assert!(!fine && said.contains(no) && !dir.join("ui/pages/product.lynrs").exists(), "{fields}: {said}");
    }
    let (fine, said) = says(&["make:crud", "product", "title", "note:text?", "pieces:int", "price:float", "in_stock:bool", "since:date?"]);
    assert!(fine && !said.contains("boot.rs") && said.contains("database/migrations/") && said.contains("_create_products.sql"), "{said}");
    // Tables that are there already, whatever they are called: words of SQL, of Rust's and Lyn's own types, one name for one and all
    std::fs::create_dir_all(dir.join("database")).unwrap();
    let db = lyn::db::Connection::open_sqlite(dir.join("database/app.sqlite").to_str().unwrap(), true).unwrap();
    db.exec("CREATE TABLE \"order\" (id INTEGER PRIMARY KEY, \"group\" TEXT, \"values\" INT, \"error\" REAL); CREATE TABLE staff (id INTEGER PRIMARY KEY, name TEXT); CREATE TABLE news (id INTEGER PRIMARY KEY, title TEXT NOT NULL, hot BOOLEAN)").unwrap();
    db.exec("CREATE TABLE nodes (id INTEGER PRIMARY KEY, rows TEXT, editing INT, clear TEXT, save TEXT, remove TEXT, n REAL); CREATE TABLE results (id INTEGER PRIMARY KEY, string TEXT)").unwrap();
    // (and whose key is a text, or a number that SQLite doesn't give)
    db.exec("CREATE TABLE lands (\"group\" TEXT PRIMARY KEY, name TEXT NOT NULL, eu BOOLEAN) WITHOUT ROWID; CREATE TABLE \"order-items\" (id INT PRIMARY KEY, name TEXT); CREATE TABLE rooms (id INTEGER PRIMARY KEY, name TEXT) WITHOUT ROWID; CREATE TABLE tokens (id VARCHAR(36) PRIMARY KEY, name TEXT)").unwrap();
    db.exec("INSERT INTO lands VALUES ('NO', 'Norway', 0); INSERT INTO \"order-items\" VALUES (7, 'cup'), (NULL, 'lost'); INSERT INTO tokens VALUES (NULL, 'lost')").unwrap();
    drop(db);
    for table in ["order", "Staff", "news", "node", "results", "land", "OrderItem", "room", "tokens"] {
        let (fine, said) = says(&["make:crud", table]);
        assert!(fine && !said.contains(".sql"), "{table}: {said}");
    }
    let (fine, said) = says(&["check", "--full"]);
    assert!(fine, "{said}");

    let port = common::free_port();
    let s = Server::wait_for(run(&["serve", "--no-hot", "--port", &port.to_string()]).current_dir(&dir), port).unwrap();
    let save = |args: &str| s.rpc("save_product", args, &[]);
    assert_eq!(save(r#"[""," Tea ","","3","4.5",true,"2026-01-02"]"#), (200, r#"{"ok":true,"result":[{"id":"1","title":" Tea ","note":"","pieces":"3","price":4.5,"in_stock":true,"since":"2026-01-02"}]}"#.into()));
    for (args, no) in [(r#"["","","","3","4",true,""]"#, "Title is missing"), (r#"["","a","","x","4",true,""]"#, "Pieces is a whole number"), (r#"["","a","","3","inf",true,""]"#, "Price is a number"), (r#"["","a","","3","4",true,"soon"]"#, "Since is a date")] {
        let (status, said) = save(args);
        assert!(status == 422 && said.contains(no), "{args}: {said}");
    }
    assert_eq!(save(r#"["7","a","","3","4",true,""]"#).0, 404);
    assert!(save(r#"["1","Green <tea>","","3","5",false,""]"#).1.contains(r#""price":5,"in_stock":false"#));
    s.has("/product", &["Green &lt;tea&gt;", "<th>In stock</th>", "<td>no</td>"]);
    assert_eq!(s.rpc("save_order", r#"["","tea & \"cups\"","3","0.5"]"#, &[]), (200, r#"{"ok":true,"result":[{"id":"1","group":"tea & \"cups\"","values":"3","error":0.5}]}"#.into()));
    assert_eq!((s.rpc("save_order", r#"["1","","4","1"]"#, &[]).0, s.rpc("delete_order", r#"["1"]"#, &[]).1), (200, r#"{"ok":true,"result":[]}"#.into()));
    assert!(s.rpc("save_node", r#"["","a","1","b","c","d","1.5"]"#, &[]).1.contains(r#""rows":"a","editing":"1","clear":"b""#));
    let land = |f: &str, args: &str| s.rpc(f, args, &[]);
    assert_eq!(land("save_land", r#"["","SE"," Sweden",true]"#), (200, r#"{"ok":true,"result":[{"id":"NO","name":"Norway","eu":false},{"id":"SE","name":" Sweden","eu":true}]}"#.into()));
    assert!(land("save_land", r#"["","SE","Sweden",true]"#).1.contains("There is one with this Group already"));
    assert!(land("save_land", &format!(r#"["","{}","Sweden",true]"#, "é".repeat(256))).1.contains("Group is too long"));
    assert_eq!((land("save_land", r#"["FI","","Finland",true]"#).0, land("save_land", "[0,1,2,3]").0), (404, 422));
    assert_eq!(land("save_land", r#"["NO","XX","Noreg <3",false]"#).1, r#"{"ok":true,"result":[{"id":"NO","name":"Noreg <3","eu":false},{"id":"SE","name":" Sweden","eu":true}]}"#);
    assert_eq!(land("delete_land", r#"["SE"]"#).1, r#"{"ok":true,"result":[{"id":"NO","name":"Noreg <3","eu":false}]}"#);
    s.has("/land", &["<th>Group</th>", "<td>NO</td>", "<td>Noreg &lt;3</td>"]);
    assert_eq!(land("save_order_item", r#"["","tea"]"#).1, r#"{"ok":true,"result":[{"id":"8","name":"tea"},{"id":"7","name":"cup"}]}"#);
    assert_eq!((land("save_room", r#"["","a"]"#).0, land("save_room", r#"["","b"]"#).1), (200, r#"{"ok":true,"result":[{"id":"2","name":"b"},{"id":"1","name":"a"}]}"#.into()));
    let made = lyn::Json::parse(&land("save_token", r#"["","","mine"]"#).1).unwrap();
    assert!(made["result"].as_array().unwrap().len() == 1 && made["result"][0]["id"].as_str().is_some_and(|id| id.len() == 32), "{made:?}");
    for page in ["order", "staff", "news", "node", "results", "land", "order_item", "room", "tokens"] {
        s.has(&format!("/{page}"), &["<h1>", "<th>"]);
    }
    // Nobody from elsewhere may see or change them, until the app has users
    let far = ["X-Forwarded-For: 203.0.113.9"];
    assert_eq!((s.ask("GET", "/product", &far, "").0, s.rpc("save_product", r#"["","a","","3","4",true,""]"#, &far).0, s.rpc("delete_product", r#"["1"]"#, &far).0), (401, 401, 401));

    // Studio writes one too, and only here
    let studio = |head: &[&str], body: &str| s.ask("POST", "/_lyn/studio/api/ui/crud", &[&["Content-Type: application/json"], head].concat(), body);
    assert_eq!(studio(&[], r#"{"model":"note"}"#).0, 403);
    assert_eq!(studio(&["X-Lyn-Studio: 1", far[0]], r#"{"model":"note"}"#).0, 403);
    let refused = studio(&["X-Lyn-Studio: 1"], r#"{"model":"../note"}"#);
    assert!(refused.0 >= 400 && refused.2.contains("can't be a name") && !dir.join("ui/note.lynrs").exists(), "{}", refused.2);
    let made = studio(&["X-Lyn-Studio: 1"], r#"{"model":"note","fields":"body:text, done:bool"}"#);
    assert!(made.0 == 200 && made.2.contains(r#""route":"/note""#) && made.2.contains(r#""table":"notes""#), "{}", made.2);
    assert!(s.rpc("delete_product", r#"["1"]"#, &[]).1.contains(r#""result":[]"#));
    // (written over while the app that has it runs)
    assert_eq!(studio(&["X-Lyn-Studio: 1"], r#"{"model":"news"}"#).0, 422);
    let over = studio(&["X-Lyn-Studio: 1"], r#"{"model":"news","force":true}"#);
    assert!(over.0 == 200 && s.ask("GET", "/news", &[], "").0 == 200, "{}", over.2);
    drop(s);

    // A table that is there gives the fields, but not those that nobody should see
    let db = lyn::db::Connection::open_sqlite(dir.join("database/app.sqlite").to_str().unwrap(), true).unwrap();
    db.exec("CREATE TABLE members (id INTEGER PRIMARY KEY, name VARCHAR(50) NOT NULL, age INTEGER, api_token TEXT, created_at TEXT)").unwrap();
    db.exec("CREATE TABLE users (id INTEGER PRIMARY KEY, email TEXT NOT NULL, password_hash TEXT NOT NULL DEFAULT 'none', remember_token TEXT, role TEXT NOT NULL DEFAULT 'member-as-ann')").unwrap();
    db.exec("INSERT INTO users (id, email, password_hash, remember_token) VALUES (1, 'ann@example.com', '$2y$12$hash-of-ann', 'token-of-ann')").unwrap();
    db.exec("CREATE TABLE logins (id INTEGER PRIMARY KEY, name TEXT, password_hash TEXT NOT NULL)").unwrap();
    drop(db);
    assert!(says(&["make:crud", "member", "name"]).1.contains("is there already"));
    for table in ["login", "user"] {
        let (fine, said) = says(&["make:crud", table]);
        assert!(fine, "{said}");
    }
    assert!(std::fs::read_to_string(dir.join("ui/pages/login.lynrs")).unwrap().contains("password_hash (can't be empty)"));
    let (fine, said) = says(&["make:crud", "member"]);
    let page = std::fs::read_to_string(dir.join("ui/pages/member.lynrs")).unwrap();
    assert!(page.contains("// Left out, as they hold secrets or rights: api_token\n"), "{page}");
    let page = page.split_once("#[derive").unwrap().1;
    assert!(fine && !said.contains(".sql") && page.contains("pub age: String") && !page.contains("token") && !page.contains("created_at"), "{said}");
    let (fine, said) = says(&["check", "--full"]);
    assert!(fine, "{said}");
    // The browser gets a page's own columns: not in the page, in its data, or in what its functions answer
    let port = common::free_port();
    let s = Server::wait_for(run(&["serve", "--no-hot", "--port", &port.to_string()]).current_dir(&dir), port).unwrap();
    let answers = [
        s.ask("GET", "/user", &[], ""),
        s.ask("GET", "/user", &["Accept: application/json"], ""),
        { let (status, said) = s.rpc("save_user", r#"["1","ann@example.org"]"#, &[]); (status, String::new(), said) },
        { let (status, said) = s.rpc("save_user", r#"["","bob@example.com"]"#, &[]); (status, String::new(), said) },
        { let (status, said) = s.rpc("delete_user", r#"["2"]"#, &[]); (status, String::new(), said) },
    ];
    for (i, (status, head, body)) in answers.iter().enumerate() {
        assert!(*status == 200 && body.contains("ann@example."), "{i}: {status} {body}");
        for secret in ["hash-of-ann", "token-of-ann", "member-as-ann", "password_hash", "remember_token", "role"] {
            assert!(!body.contains(secret) && !head.contains(secret), "{i}: {secret}: {body}");
        }
    }
    drop(s);
    let db = lyn::db::Connection::open_sqlite(dir.join("database/app.sqlite").to_str().unwrap(), true).unwrap();
    let ann = db.query("SELECT password_hash, remember_token FROM users WHERE id = 1", &[]).unwrap();
    assert_eq!((ann[0].get("password_hash").unwrap().as_str(), ann[0].get("remember_token").unwrap().as_str()), (Some("$2y$12$hash-of-ann"), Some("token-of-ann")), "saving leaves them as they are");
}

/// An app that is updated finds everything in the database that v0.4.1 made: who has an account, who is signed in, who may do
/// what, jobs that wait, live events. Nobody is asked anything, and nothing is lost.
#[test]
fn the_database_of_the_last_release() {
    use lyn::auth::{AuthManager, Permissions};
    use lyn::queue::Queue;
    use lyn::{Json, Request};
    fresh("old.db");
    let path = format!("{}/old.db", env!("CARGO_TARGET_TMPDIR"));
    let open = || lyn::db::Connection::open_sqlite(&path, true).unwrap();
    open().exec(include_str!("upgrade/v0.4.1.sql")).unwrap();
    const ANN: &str = "lyn_session=854fc67a0c43329b8eb7135bfd829d71b444b9419eba9c2263b01c5c0dabfb56.qiMyPTmjkAfUFlZeaqF7vTwJvjb58hpJGHKpWrcKTLY";

    // The app itself, twice: it changes the tables once
    for _ in 0..2 {
        let s = start("old.db", &[]);
        assert!(page(&s, "/team", ANN).2.contains("Signed in: Ann") && call(&s, "team_secret", "[]", ANN).0 == 200);
        let (status, body, cookie) = call(&s, "enter", r#"["bob@example.com","battery staple"]"#, "");
        assert!(status == 200 && call(&s, "add_note", r#"["Buy tea"]"#, &cookie.unwrap()).1.contains("Bob"), "{body}");
        assert_eq!(call(&s, "enter", r#"["ann@example.com","battery staple"]"#, "").0, 401);
    }

    let db = open();
    let auth = AuthManager::with_database(SECRET, false, &db).unwrap();
    let perms = Permissions::new();
    perms.attach_db(db.clone()).unwrap();
    assert!(perms.check(Some("1"), "anything") && perms.check(Some("2"), "cups.view") && !perms.check(Some("2"), "cups.save"));
    assert_eq!((perms.role_by_slug("admin").unwrap().id, perms.user_groups()[0].name.as_str()), (2, "Night Shift"));
    assert_eq!(perms.create_role("New", "new", "").unwrap().id, 4, "no role gets the number of one that is gone");
    let users: Vec<String> = auth.list_users().into_iter().map(|u| u.name).collect();
    assert_eq!(users, ["Ann", "Bob"]);

    // The job that waits is done, and the one that failed tells pages no more than that
    let q = Queue::with_sqlite(db.clone()).unwrap();
    let (tx, rx) = std::sync::mpsc::channel();
    q.register("wash", move |_, p| {
        tx.send(p.to_json_string()).map_err(|e| e.to_string())?;
        Ok(Json::Bool(true))
    });
    let old = q.job_progress(1).unwrap().to_json_string();
    assert!(old.contains("The job failed") && !old.contains("hunter2"), "{old}");
    assert_eq!((q.failed().len(), q.work("default", 9), rx.recv().unwrap()), (1, 1, r#"{"cup":1,"to":"é"}"#.to_string()));
    assert!(q.retry(1) && q.failed().is_empty());

    // Pages that were open go on from the event they had
    let hub = lyn::live::LiveHub::new();
    hub.use_database(&db).unwrap();
    hub.channel("cups", |_, _| true);
    let after = |n: i64| {
        let j = Json::parse(&hub.handle_http(&Request::new("GET", format!("/_lyn/live?channels=cups&since={n}").as_str())).body_string()).unwrap();
        let all: Vec<String> = j["events"].as_array().unwrap().iter().map(|e| e["payload"].to_json_string()).collect();
        (j["cursor"].as_i64().unwrap(), all.join(" "))
    };
    assert_eq!(after(1), (3, "2 3".into()));
    hub.publish("cups", Json::Int(4));
    let (cursor, news) = after(3);
    assert!(cursor > 1_700_000_000_000 && news == "4", "{cursor} {news}");
    assert_eq!(lyn::cache::Cache::database(&db).unwrap().get("greeting").unwrap().as_deref(), Some("hello"));

    // Its migrations are known as those that ran
    let dir = std::path::Path::new(env!("CARGO_TARGET_TMPDIR")).join("old-migrations");
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).unwrap();
    std::fs::write(dir.join("001_cups.sql"), "CREATE TABLE cups (id INTEGER);\n-- down\nDROP TABLE cups;\n").unwrap();
    std::fs::write(dir.join("002_plates.sql"), "CREATE TABLE plates (id INTEGER PRIMARY KEY);\n").unwrap();
    assert_eq!(lyn::db::Migrator::from_dir(&dir).unwrap().migrate(&db).unwrap(), ["002_plates"]);
    std::fs::remove_dir_all(&dir).unwrap();
    drop(db);
    fresh("old.db");
}
