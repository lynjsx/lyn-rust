//! An app of one's own (`tests/native_app`), built by `lynrs` and run: its server functions and everything else it does
//! in Rust, what the browser code does after each click (with Node, when there is one), who gets which data, and what
//! the compiler refuses.

use std::io::{Read, Write};
use std::net::{TcpListener, TcpStream};
use std::path::{Path, PathBuf};
use std::process::{Child, Command, Stdio};
use std::sync::{Mutex, OnceLock};
use std::time::{Duration, Instant};

use lyn::compiler::LynConfig;
use lyn::native::codegen::translate;
use lyn::native::run::Builder;

/// The app as a program, built once.
fn program() -> &'static (PathBuf, PathBuf) {
    static APP: OnceLock<(PathBuf, PathBuf)> = OnceLock::new();
    APP.get_or_init(|| {
        let from = Path::new(env!("CARGO_MANIFEST_DIR")).join("tests/native_app");
        let dir = Path::new(env!("CARGO_TARGET_TMPDIR")).join("native_app");
        for part in ["ui", "public", "database"] {
            let _ = std::fs::remove_dir_all(dir.join(part));
        }
        for db in ["app.db", "app.db-wal", "app.db-shm"] {
            let _ = std::fs::remove_file(dir.join(db));
        }
        copy(&from, &dir);
        let exe = Builder::new(&dir, false).and_then(|b| b.build(&LynConfig::load(&dir))).unwrap_or_else(|e| panic!("the app doesn't build:\n{e}"));
        (dir, exe)
    })
}

fn copy(from: &Path, to: &Path) {
    std::fs::create_dir_all(to).unwrap();
    for e in std::fs::read_dir(from).unwrap().flatten() {
        let name = e.file_name();
        if name.to_string_lossy().starts_with('.') {
            continue;
        }
        if e.path().is_dir() {
            copy(&e.path(), &to.join(name));
        } else {
            std::fs::copy(e.path(), to.join(name)).unwrap();
        }
    }
}

struct Server {
    port: u16,
    child: Child,
}

impl Drop for Server {
    fn drop(&mut self) {
        let _ = self.child.kill();
        let _ = self.child.wait();
    }
}

impl Server {
    fn start(env: &[(&str, &str)]) -> Self {
        let (dir, exe) = program();
        // (one at a time, so that two don't find the same port free)
        static ONE: Mutex<()> = Mutex::new(());
        let _one = ONE.lock().unwrap_or_else(|e| e.into_inner());
        for _ in 0..5 {
            if let Some(s) = Self::try_start(dir, exe, env) {
                return s;
            }
        }
        panic!("the app didn't start");
    }

    fn try_start(dir: &Path, exe: &Path, env: &[(&str, &str)]) -> Option<Self> {
        let port = TcpListener::bind("127.0.0.1:0").unwrap().local_addr().unwrap().port();
        let mut cmd = Command::new(exe);
        cmd.current_dir(dir).args(["--port", &port.to_string()]).stdout(Stdio::null());
        for k in ["LYN_ENV", "APP_ENV", "LYN_ADMIN_PASSWORD", "ADMIN_PASSWORD"] {
            cmd.env_remove(k);
        }
        let mut s = Server { port, child: cmd.envs(env.iter().copied()).spawn().unwrap() };
        let until = Instant::now() + Duration::from_secs(20);
        while Instant::now() < until {
            std::thread::sleep(Duration::from_millis(30));
            if s.child.try_wait().unwrap().is_some() {
                return None; // the port was taken
            }
            if TcpStream::connect(("127.0.0.1", port)).is_ok() {
                return Some(s);
            }
        }
        None
    }

    /// The status, the headers and the body.
    fn ask(&self, method: &str, path: &str, headers: &[&str], body: &str) -> (u16, String, String) {
        let mut s = TcpStream::connect(("127.0.0.1", self.port)).unwrap();
        let host = if headers.iter().any(|h| h.starts_with("Host:")) { String::new() } else { format!("Host: 127.0.0.1:{}\r\n", self.port) };
        let more: String = headers.iter().map(|h| format!("{h}\r\n")).collect();
        write!(s, "{method} {path} HTTP/1.1\r\n{host}{more}Content-Length: {}\r\nConnection: close\r\n\r\n{body}", body.len()).unwrap();
        let mut all = Vec::new();
        s.read_to_end(&mut all).unwrap();
        let all = String::from_utf8_lossy(&all).into_owned();
        let (head, body) = all.split_once("\r\n\r\n").unwrap_or((&all, ""));
        (head.split(' ').nth(1).unwrap().parse().unwrap(), head.to_string(), body.to_string())
    }

    fn get(&self, path: &str) -> (u16, String) {
        let (s, _, b) = self.ask("GET", path, &[], "");
        (s, b)
    }

    fn rpc(&self, f: &str, args: &str, headers: &[&str]) -> (u16, String) {
        let mut h = vec!["Content-Type: application/json", "X-Lyn-Rpc: 1"];
        h.extend(headers);
        let (s, _, b) = self.ask("POST", "/_lyn/rpc", &h, &format!(r#"{{"fn":"{f}","args":{args}}}"#));
        (s, b)
    }
}

/// What a proxy on the same machine passes on.
const PROXIED: &[&str] = &["Host: shop.example.com", "X-Forwarded-For: 203.0.113.9", "X-Forwarded-Proto: https"];

#[test]
fn runs_the_apps_own_rust() {
    let s = Server::start(&[]);
    let (status, home) = s.get("/");
    assert_eq!(status, 200);
    assert!(home.contains("<h1>mine 42</h1>"), "{home}");
    assert!(home.contains("<title>Home</title>"));
    assert!(home.contains("<h2>3 tasks</h2>"));
    assert!(home.contains("Ship &lt;it&gt;: 1.5 <b class=\"badge hot\">high<i> first</i></b>"), "{home}");
    assert!(home.contains("<p>quiet   x</p>"), "{home}");

    // Server functions: their own code, their parameters checked
    assert_eq!(s.rpc("shout", r#"["hey"]"#, &[]), (200, r#"{"ok":true,"result":"HEARD HEY"}"#.into()));
    assert_eq!(s.rpc("add_all", "[[1,2],4]", &[]).1, r#"{"ok":true,"result":7}"#);
    let renamed = s.rpc("rename", r#"[{"id":1,"title":"a","points":2,"level":"Low","tags":[]},"b"]"#, &[]).1;
    assert_eq!(renamed, r#"{"ok":true,"result":{"id":1,"title":"b","points":2,"level":"Low","tags":[]}}"#);
    for (f, args, status, says) in [
        ("shout", "[3]", 422, "text must be a string"),
        ("shout", r#"["a","b"]"#, 400, "takes 1 values"),
        ("rename", r#"[{"id":1.5},"b"]"#, 422, "task id must be a whole number"),
        ("half", "[3]", 422, "3 is odd"),
        // No browser code calls this one, so no browser can
        ("vault", "[]", 404, "Unknown server function"),
    ] {
        let (got, body) = s.rpc(f, args, &[]);
        assert_eq!(got, status, "{f}: {body}");
        assert!(body.contains(says), "{f}: {body}");
    }
    assert_eq!(s.rpc("boom", "[7]", &[]).0, 500);
    assert_eq!(s.rpc("boom", "[1]", &[]).1, r#"{"ok":true,"result":2}"#);

    // Pages and endpoints with parameters
    assert!(s.get("/item/7?q=x").1.contains("<h1>Item 7</h1><p>x /item/7</p>"), "{}", s.get("/item/7?q=x").1);
    assert_eq!(s.get("/item/seven").0, 404);
    assert!(s.get("/nowhere").1.contains("Nothing here"));
    let (status, head, _) = s.ask("GET", "/go", &[], "");
    assert_eq!(status, 302);
    assert!(head.contains("Location: /item/1"));
    assert_eq!(s.get("/panics").0, 500);
    assert_eq!(s.get("/api/health"), (200, "ok".into()));
    assert_eq!(s.get("/api/tasks/2"), (200, "\"Docs\"".into()));
    assert!(s.get("/api/tasks/2?full=true").1.contains("\"points\":0.25"));
    assert_eq!(s.get("/api/tasks/9"), (404, r#"{"error":"no such task"}"#.into()));
    let json = &["Content-Type: application/json"];
    let (status, _, body) = s.ask("POST", "/api/tasks", json, r#"{"title":"new","tags":["a"]}"#);
    assert_eq!(status, 200, "{body}");
    assert_eq!(s.ask("POST", "/api/tasks", json, r#"{"title":"new"}"#).0, 400);

    // A page without state brings no JavaScript of its own
    assert!(!home.contains("register(\"Index\""));
}

/// `#[auth]`, `#[permission]` and `#[rate_limit]` on pages, endpoints and server functions; the app's users have a cookie.
#[test]
fn guards_run() {
    let s = Server::start(&[]);
    let (ann, bob) = ("Cookie: who=ann", "Cookie: who=bob");
    assert_eq!(s.rpc("mine", "[]", &[]).0, 401);
    assert_eq!(s.rpc("mine", "[]", &[bob]).0, 200);
    assert_eq!(s.rpc("notes", "[]", &[]).0, 401);
    assert_eq!(s.rpc("notes", "[]", &[bob]).0, 403);
    assert_eq!(s.rpc("notes", "[]", &[ann]).0, 200);
    for path in ["/api/secret", "/reports"] {
        let with = |h: &[&str]| s.ask("GET", path, h, "").0;
        assert_eq!(with(&[]), if path == "/reports" { 302 } else { 401 });
        assert_eq!((with(&[bob]), with(&[ann])), (403, 200));
    }
    // A component without its permission is nothing, and its data stays here
    for (who, there) in [(&[][..], false), (&[bob], false), (&[ann], true)] {
        let page = s.ask("GET", "/team", who, "").2;
        assert!(page.contains("<h1>Team</h1>"));
        assert_eq!(page.contains("PAY"), there, "{who:?} {page}");
    }
    assert_eq!((s.rpc("rare", "[]", &[]).0, s.rpc("rare", "[]", &[]).0, s.rpc("rare", "[]", &[]).0), (200, 200, 429));
}

/// What `lynrs new`, `make:crud` and the UI kit write is an app that compiles.
#[test]
fn generated_code_compiles() {
    for preset in ["--minimal", "--api", "--saas", ""] {
        let dir = Path::new(env!("CARGO_TARGET_TMPDIR")).join(format!("new{preset}"));
        let _ = std::fs::remove_dir_all(&dir);
        let mut args = vec!["lynrs".to_string(), "new".into(), dir.to_string_lossy().into_owned()];
        args.extend((!preset.is_empty()).then(|| preset.to_string()));
        assert_eq!(lyn::cli::run(&args, &mut Vec::new()), 0);
        for c in lyn::ui::BUILTIN_COMPONENTS {
            lyn::ui::UiKit::add_to_project(&dir, c.name, false).unwrap();
        }
        lyn::ui::UiKit::generate_crud(&dir, "orders", false).unwrap();
        let mut out = Vec::new();
        let code = lyn::cli::run(&["lynrs".into(), "check".into(), dir.to_string_lossy().into_owned()], &mut out);
        assert_eq!(code, 0, "{preset}: {}", String::from_utf8_lossy(&out));
    }
}

/// Only what browser code calls can be called; anything else is as unknown as a name that doesn't exist.
#[test]
fn only_called_functions_are_reachable() {
    let s = Server::start(&[]);
    let mut both: Vec<&str> = PROXIED.to_vec();
    both.push("Cookie: who=ann");
    for who in [&[][..], &["Cookie: who=ann"], &["Cookie: who=admin@localhost"], PROXIED, &both] {
        assert_eq!(s.rpc("shout", r#"["hey"]"#, who), (200, r#"{"ok":true,"result":"HEARD HEY"}"#.into()));
        assert_eq!(s.rpc("ticks", "[1]", who).0, 200); // (of live())
        assert_eq!(s.rpc("greet", "[]", who).1, r#"{"ok":true,"result":"hello"}"#); // (not the one of team.lynrs)
        let unknown = s.rpc("no_such_function", "[]", who);
        assert_eq!(unknown.0, 404);
        for (f, what) in [
            ("vault", "a public function that only the server calls"),
            ("tasks", "another"),
            ("heard", "another"),
            ("team_size", "one that nothing calls"),
            ("only_unused", "one that only a component no page has calls"),
            ("code_is", "a private function"),
            ("day", "a private function whose value a page shows"),
            ("Index", "a page"),
            ("Card", "a component"),
            ("health", "an endpoint"),
            ("forget_all", "an admin function"),
            ("everyone", "an admin function with an address"),
            ("for_readers", "an admin function with a permission"),
            ("__rpc_shout", "what lynrs writes"),
        ] {
            let (status, body) = s.rpc(f, "[]", who);
            assert_eq!((status, body.replace(f, "no_such_function")), unknown, "{f}: {what}, as {who:?}");
        }
    }
}

/// What has `#[admin]` is only for who the Admin Console lets in, wherever it is called.
#[test]
fn the_admin_console_and_its_functions_are_closed() {
    let dev = Server::start(&[]);
    let everywhere = |s: &Server, who: &[&str]| {
        let mut h = vec!["X-Lyn-Admin: 1"];
        h.extend(who);
        let invoke = {
            let mut h = h.clone();
            h.push("Content-Type: application/json");
            s.ask("POST", "/_lyn/admin/api/invoke", &h, r#"{"id":"forget_all","args":{}}"#)
        };
        [{ let a = s.ask("GET", "/api/everyone", who, ""); (a.0, a.2) }, { let a = s.ask("GET", "/_lyn/admin/api/schema", &h, ""); (a.0, a.2) }, (invoke.0, invoke.2)]
    };
    // In development, this computer is let in
    for (status, _) in everywhere(&dev, &[]) {
        assert_eq!(status, 200);
    }
    // A request through a proxy isn't this computer's, whoever is signed in
    let mut ann: Vec<&str> = PROXIED.to_vec();
    ann.push("Cookie: who=ann");
    for who in [PROXIED, &["Host: shop.example.com"], &["X-Forwarded-For: 203.0.113.9"], &ann] {
        for (status, body) in everywhere(&dev, who) {
            assert!(matches!(status, 401 | 403), "{who:?} {status} {body}");
            assert!(!body.contains("F0RGOT"), "{body}");
        }
        for path in ["/_lyn/studio", "/_lyn/studio/api/overview", "/_lyn/studio/api/env", "/_lyn/hmr"] {
            assert_eq!(dev.ask("GET", path, who, "").0, 403, "{path} {who:?}");
        }
        let mut h = who.to_vec();
        h.extend(["X-Lyn-Admin: 1", "Content-Type: application/json"]);
        assert_eq!(dev.ask("POST", "/_lyn/admin/api/dev-login", &h, "{}").0, 403);
    }
    // One with a permission of its own asks for that too, and the Console is the only way to it
    let readers = |who: &str| dev.ask("POST", "/_lyn/admin/api/invoke", &["X-Lyn-Admin: 1", "Content-Type: application/json", who], r#"{"id":"for_readers","args":{}}"#);
    assert!(readers("Cookie: who=ann").2.contains("41"));
    for who in ["Cookie: who=bob", "X-Nobody: 1"] {
        assert!(!readers(who).2.contains("41"), "{who}");
    }

    // With a password, nobody is let in without it: not this computer, and not the app's own users
    for env in [&[("LYN_ADMIN_PASSWORD", "open sesame")][..], &[("LYN_ADMIN_PASSWORD", "open sesame"), ("LYN_ENV", "production"), ("APP_SECRET", "0123456789abcdef0123456789abcdef")]] {
        let s = Server::start(env);
        for who in [&[][..], &["Cookie: who=ann"], &["Cookie: who=admin@localhost"]] {
            for (status, body) in everywhere(&s, who) {
                assert!(matches!(status, 401 | 403), "{who:?} {status} {body}");
            }
        }
        let login = |password: &str| s.ask("POST", "/_lyn/admin/api/login", &["X-Lyn-Admin: 1", "Content-Type: application/json"], &format!(r#"{{"password":"{password}"}}"#));
        assert_eq!(login("guess").0, 401);
        let (status, head, _) = login("open sesame");
        assert_eq!(status, 200);
        let cookie = head.lines().find_map(|l| l.strip_prefix("Set-Cookie: ")).unwrap().split(';').next().unwrap().to_string();
        for (status, body) in everywhere(&s, &[&format!("Cookie: {cookie}")]) {
            assert_eq!(status, 200, "{body}");
        }
        if env.len() > 1 {
            assert_eq!(s.ask("GET", "/_lyn/studio", &[], "").0, 404);
        }
    }
}

/// An app whose users include its admins: the callback decides, and an ordinary signed-in user is not one of them, nor is
/// this computer.
#[test]
fn the_admin_callback_keeps_ordinary_users_out() {
    for production in [false, true] {
        let mut env = vec![("BOSS", "1")];
        if production {
            env.extend([("LYN_ENV", "production"), ("APP_SECRET", "0123456789abcdef0123456789abcdef")]);
        }
        let s = Server::start(&env);
        let all = |who: &str| {
            let h = ["X-Lyn-Admin: 1", "Content-Type: application/json", who];
            [
                s.ask("GET", "/_lyn/admin/api/schema", &h, "").0,
                s.ask("GET", "/_lyn/admin/api/rbac", &h, "").0,
                s.ask("POST", "/_lyn/admin/api/invoke", &h, r#"{"id":"forget_all","args":{}}"#).0,
                s.ask("GET", "/api/everyone", &h, "").0,
            ]
        };
        assert_eq!(all("Cookie: who=boss"), [200; 4]);
        for who in ["Cookie: who=ann", "Cookie: who=bob", "Cookie: who=admin@localhost", "X-Nobody: 1"] {
            assert!(all(who).iter().all(|s| matches!(s, 401 | 403)), "{who} {:?} production: {production}", all(who));
        }
        // (ann may read notes: she is signed in, just not an admin)
        assert_eq!(s.rpc("notes", "[]", &["Cookie: who=ann"]).0, 200);
        let h = ["X-Lyn-Admin: 1", "Content-Type: application/json", "Cookie: who=ann"];
        assert_eq!(s.ask("POST", "/_lyn/admin/api/dev-login", &h, "{}").0, if production { 403 } else { 200 });
    }
}

fn cli(args: &[&str]) -> (u8, String) {
    let mut out = Vec::new();
    let all: Vec<String> = std::iter::once("lynrs").chain(args.iter().copied()).map(str::to_string).collect();
    let code = lyn::cli::run(&all, &mut out);
    (code, String::from_utf8(out).unwrap())
}

/// `lynrs migrate` runs the app's migrations, once, and undoes them.
#[test]
fn migrations_run() {
    let dir = Path::new(env!("CARGO_TARGET_TMPDIR")).join("migrations");
    let _ = std::fs::remove_dir_all(&dir);
    copy(&Path::new(env!("CARGO_MANIFEST_DIR")).join("tests/native_app/database"), &dir.join("database"));
    std::fs::write(dir.join(".env"), "DB_PATH=data.sqlite\n").unwrap();
    let d = dir.to_str().unwrap();
    let count = || lyn::db::Connection::open_sqlite(dir.join("data.sqlite").to_str().unwrap(), false).unwrap().scalar_int("SELECT COUNT(*) FROM visits", &[]);

    assert!(cli(&["migrate:status", d]).1.contains("nothing has run"));
    assert_eq!(cli(&["migrate", d]), (0, "Ran 001_visits\nRan 002_mark\n".into()));
    assert_eq!(count(), Ok(1));
    assert!(cli(&["migrate", d]).1.contains("up to date"));
    assert_eq!(count(), Ok(1));

    std::fs::write(dir.join("database/migrations/003_more.sql"), "INSERT INTO visits (page) VALUES ('/x');").unwrap();
    std::fs::write(dir.join("database/migrations/004_bad.sql"), "INSERT INTO visits (page) VALUES ('/y'); INSERT INTO nowhere VALUES (1);").unwrap();
    let (code, said) = cli(&["migrate", d]);
    assert_eq!(code, 1);
    assert!(said.contains("004_bad: no such table"), "{said}");
    assert_eq!(count(), Ok(2)); // (the bad one left nothing behind)
    assert_eq!(cli(&["migrate:status", d]).1, "ran (batch 1)  001_visits\nran (batch 1)  002_mark\nran (batch 2)  003_more\npending  004_bad\n");
    let (code, said) = cli(&["migrate:rollback", d]);
    assert!(code == 1 && said.contains("003_more: it says nothing after a line `-- down`"), "{said}");
    std::fs::write(dir.join("database/migrations/003_more.sql"), "INSERT INTO visits (page) VALUES ('/x');\n-- down\nDELETE FROM visits WHERE page = '/x';").unwrap();
    assert_eq!(cli(&["migrate:rollback", d]).1, "Rolled back 003_more\n");
    assert_eq!(cli(&["migrate:rollback", d]).1, "Rolled back 002_mark\nRolled back 001_visits\n");
    assert!(count().is_err());
    assert!(cli(&["migrate:rollback", d]).1.contains("nothing to roll back"));
}

/// The app's jobs and scheduled tasks are run by the app, which is where their code is.
#[test]
fn jobs_and_tasks_are_the_apps() {
    let s = Server::start(&[]);
    let (dir, exe) = program();
    let app = |args: &[&str]| {
        let out = Command::new(exe).current_dir(dir).args(args).output().unwrap();
        String::from_utf8_lossy(&out.stdout).into_owned()
    };
    let before: i64 = s.get("/api/visits").1.parse().unwrap();
    let after = s.ask("POST", "/api/visits", &["Content-Type: application/json"], r#"{"page":"/jobs"}"#).2;
    assert_eq!(after, (before + 1).to_string());
    assert!(app(&["schedule:list"]).contains("tidy"));
    let db = lyn::db::Connection::open_sqlite(dir.join("app.db").to_str().unwrap(), true).unwrap();
    let queue = lyn::queue::Queue::with_sqlite(db).unwrap();
    queue.dispatch("mark", lyn::Json::from_pairs([("page", lyn::Json::from("/jobs"))]), Default::default()).unwrap();
    assert_eq!(app(&["queue:work"]), "1 job(s) done\n");
    assert_eq!(app(&["schedule:run"]), "tidy: done\n");
    assert_eq!(s.get("/api/visits").1, before.to_string());
}

/// `lynrs check --full` has what only rustc knows, at the line of the `.lynrs` file.
#[test]
fn check_full_has_the_errors_of_rustc() {
    let dir = Path::new(env!("CARGO_TARGET_TMPDIR")).join("full");
    let _ = std::fs::remove_dir_all(dir.join("ui"));
    std::fs::create_dir_all(dir.join("ui/pages")).unwrap();
    std::fs::write(dir.join("lyn.json"), "{}").unwrap();
    let page = |body: &str| std::fs::write(dir.join("ui/pages/index.lynrs"), format!("pub fn count() -> i64 {{\n    {body}\n}}\n\npub fn Index() -> Node {{ return (<p>{{count()}}</p>); }}\n")).unwrap();
    let d = dir.to_str().unwrap();
    page("\"three\"");
    assert_eq!(cli(&["check", d]).0, 0);
    let (code, said) = cli(&["check", d, "--full"]);
    assert_eq!(code, 1);
    assert!(said.starts_with("ui/pages/index.lynrs:2: error[E0308]: mismatched types\n    \"three\""), "{said}");
    let (_, json) = cli(&["check", d, "--full", "--format=json"]);
    let found = lyn::Json::parse(&json).unwrap();
    assert_eq!(found["diagnostics"][0]["file"].as_str(), Some("ui/pages/index.lynrs"));
    assert_eq!((found["diagnostics"][0]["line"].as_i64(), found["diagnostics"][0]["code"].as_str()), (Some(2), Some("E0308")));
    page("3");
    assert_eq!(cli(&["check", d, "--full"]).0, 0);
}

/// Of a list of rows, the page has the fields that browser code reads.
#[test]
fn a_page_has_only_the_fields_it_reads() {
    let s = Server::start(&[]);
    let page = s.get("/p/list").1;
    assert!(page.contains(r#"{"id":2,"name":"P2","boss":{"name":"B2"},"notes":[{"text":"n0"},{"text":"n1"}]}"#), "{page}");
    assert!(!page.contains("H1DDEN") && !page.contains("password_hash"), "{page}");
    // (a handler that keeps a whole row needs all of it)
    assert!(s.get("/p/whole").1.contains("H1DDEN"));
}

/// `live()` and `publish()`: the channels of the app's components are open, and no others.
#[test]
fn live_values() {
    let s = Server::start(&[]);
    let page = s.get("/live").1;
    assert!(page.contains(r#""live":{"n":{"channel":"ticks","rpc":"ticks","args":[10]}}"#), "{page}");
    assert_eq!(s.rpc("tick", "[]", &[]).1, r#"{"ok":true,"result":1}"#);
    let (status, body) = s.get("/_lyn/live?channels=ticks&since=0");
    assert!(status == 200 && body.contains(r#""channel":"ticks""#), "{body}");
    assert!(!s.get("/_lyn/live?channels=ticks&since=1").1.contains(r#""channel":"ticks""#));
    assert_eq!(s.get("/_lyn/live?channels=other").0, 403);
    assert_eq!(s.rpc("ticks", "[10]", &[]).1, r#"{"ok":true,"result":10}"#);
}

#[test]
fn browser_code_does_what_the_rust_does() {
    if Command::new("node").arg("--version").output().is_err() {
        eprintln!("skipped: there is no node");
        return;
    }
    let s = Server::start(&[]);
    let script = Path::new(env!("CARGO_MANIFEST_DIR")).join("tests/native_test.mjs");
    let out = Command::new("node").arg(script).arg(format!("http://127.0.0.1:{}", s.port)).output().unwrap();
    assert!(out.status.success(), "{}{}", String::from_utf8_lossy(&out.stdout), String::from_utf8_lossy(&out.stderr));
}

fn problems(src: &str) -> Vec<String> {
    let base = "pub struct Row { pub id: i64, pub name: String, pub vip: bool }\npub fn rows() -> Vec<Row> { vec![] }\npub fn save(x: &str) -> String { x.into() }\npub fn Badge(n: i64) -> Node { return (<b>{n}</b>); }\n";
    let app = translate(vec![("ui/base.lynrs".into(), base.into()), ("ui/pages/a.lynrs".into(), src.into())], "ui/pages");
    app.problems.iter().map(|p| format!("{}:{} {} {}", p.file, p.line, p.code, p.message)).collect()
}

/// What can't be followed is an error at its line, never a page that goes stale or shows something else.
#[test]
fn what_cant_be_followed_is_an_error_at_its_line() {
    let comp = |body: &str| format!("#[route(\"GET\", \"/a\")]\npub fn A() -> Node {{\n    let mut n = state(0);\n    {body}\n}}\n");
    for (body, line, says) in [
        // Conditions on state
        ("let list = rows();\nfor r in &list { if r.id == n { return (<p>found</p>); } }\nreturn (<p>{n}</p>);", 5, "LYNRS014 a return in a loop"),
        ("if n > 0 { return (<p>a</p>); }\nlet list = save(&n.to_string());\nreturn (<p>{list}</p>);", 5, "LYNRS012 save() runs on the server"),
        ("let list = rows();\nlet mut first = list[0].name.clone();\nif n > 0 { first.insert(0, 'x'); }\nreturn (<p>{first}</p>);", 6, "LYNRS012 the browser can't run .insert()"),
        ("let mut x = Row { id: 1, name: String::new(), vip: false };\nif n > 0 { x.id = 2; }\nreturn (<p>{x.id}</p>);", 5, "LYNRS014 `x` depends on state"),
        ("if n > 0 { return (<p><Badge n={1} /></p>); }\nreturn (<p>{n}</p>);", 4, "LYNRS013 <Badge>"),
        ("return (<p><Badge n={n} /></p>);", 4, "LYNRS013 <Badge>"),
        ("return (<p><Badge n={1} onClick={|| n += 1} /></p>);", 4, "LYNRS013"),
        ("return (<p><Badge /></p>);", 4, "LYNRS013 <Badge> needs `n`"),
        ("return (<p><Badg n={1} /></p>);", 4, "LYNRS013 there is no component <Badg>"),
        // What the server can't decide
        ("let key = save(\"k\");\nreturn (<ul>{rows().iter().map(|r| <li>{n}{if r.vip { key.clone() } else { String::new() }}</li>)}</ul>);", 5, "LYNRS014 the server can't tell"),
        // What the browser can't run
        ("return (<p>{save(&n.to_string())}</p>);", 4, "LYNRS012 save() runs on the server"),
        ("return (<button onClick={|| n = std::process::id()}>{n}</button>);", 4, "LYNRS012 the browser can't run std::process::id()"),
        ("return (<button onClick={|| n = missing(1)}>{n}</button>);", 4, "LYNRS012 the browser doesn't know missing()"),
        ("return (<button onClick={|| m = 1}>{n}</button>);", 4, "LYNRS012 `m` isn't a state"),
        ("return (<button onClick={|| n = \"x\"}>{n}</button>);", 4, "LYNRS012 `n` is a whole number, and this is a string"),
        ("return (<button onClick={|| { save(); }}>{n}</button>);", 4, "LYNRS012 save() takes 1 value, and 0 given"),
        ("return (<p>{format!(\"{:?}\", n)}</p>);", 4, "LYNRS012 the browser can't write a value that way"),
        ("let label = if n > 0 { \"a\" } else { \"b\" };\nreturn (<button onClick={|| label = \"c\"}>{label}</button>);", 5, "LYNRS012 `label` is computed again"),
        ("n += 1;\nreturn (<p>{n}</p>);", 4, "LYNRS012 `n` is a state"),
        ("if true { let m = state(1); }\nreturn (<p>{n}</p>);", 4, "LYNRS003 state() must be at the top"),
        ("let (a, b, c) = call(\"/api\", true);\nreturn (<p>{n}</p>);", 4, "LYNRS003 write call(get("),
        ("let (a, b) = call(get(\"/api\"));\nreturn (<p>{n}{b}</p>);", 4, "LYNRS003 call() gives (data, status"),
        ("let (a, _, _, _, run, ..) = call(get(\"/api\"));\nreturn (<p>{n}{run(1)}</p>);", 5, "LYNRS012 `run` starts a request"),
        // Markup
        ("return (<p>{n}</b>);", 4, "LYNRS001 expected </p>, found </b>"),
        ("return (<a onclick={|| n += 1}>{n}</a>);", 4, "LYNRS006"),
        ("return (<iframe srcdoc={n}></iframe>);", 4, "LYNRS005"),
        ("return (<p html={\"x\"}>{n}</p>);", 4, "LYNRS002"),
    ] {
        let got = problems(&comp(body));
        let want = format!("ui/pages/a.lynrs:{line} {says}");
        assert!(got.iter().any(|g| g.starts_with(&want)), "{body}\nwant {want}\ngot  {got:#?}");
    }
    // Attributes that would guard nothing
    for (src, says) in [
        ("#[auth]\npub fn B() -> Node { return (<p/>); }\n#[route(\"GET\", \"/\")]\npub fn A() -> Node { return (<B/>); }", "LYNRS011 #[auth] guards a page"),
        ("#[permission(\"x.y\")]\npub fn helper() -> i64 { 1 }\npub fn A() -> Node { return (<p>{helper()}</p>); }", "LYNRS011 no browser calls helper()"),
        ("#[rate_limit(max = 1, decay = 1)]\npub fn helper() -> i64 { 1 }\npub fn A() -> Node { return (<p>{helper()}</p>); }", "LYNRS011 no browser calls helper()"),
        ("#[route(\"GET\", \"/\")]\n#[middleware(\"Audit\")]\npub fn A() -> Node { return (<p/>); }", "LYNRS011 #[middleware(\"Audit\")] doesn't run"),
        ("#[route(\"GET\", \"/\")]\n#[admin(group = \"x\")]\npub fn A() -> Node { return (<p/>); }", "LYNRS011 #[admin] is for functions that return data"),
        ("#[admin(group = \"x\")]\npub fn wipe() -> i64 { 1 }\npub fn A() -> Node { let mut n = state(1); return (<p onClick={|| n = wipe()}>{n}</p>); }", "LYNRS011 wipe() has #[admin]"),
        ("#[admin(group = \"x\")]\npub fn all() -> i64 { 1 }\npub fn A() -> Node { let mut n = live(\"all\", all()); return (<p>{n}</p>); }", "LYNRS011 all() has #[admin]"),
        ("#[route(\"GET\", \"/\")]\npub fn A(admin: bool) -> Node { return (<p/>); }", "LYNRS016 `admin` isn't in the page's address"),
        ("#[route(\"GET\", \"/\")]\npub fn A() -> Node { return (<p/>); }\n#[route(\"GET\", \"/\")]\npub fn B() -> Node { return (<p/>); }", "LYNRS010 GET / is already A"),
        ("pub fn B() -> Node { return (<p/>); }\npub fn C() -> Node { return (<p/>); }", "LYNRS010 which of B, C is the page?"),
    ] {
        let got = problems(src);
        assert!(got.iter().any(|g| g.contains(says)), "{src}\nwant {says}\ngot  {got:#?}");
    }
}

/// The code in the README is an app that compiles.
#[test]
fn the_readme_compiles() {
    let readme = std::fs::read_to_string(Path::new(env!("CARGO_MANIFEST_DIR")).join("README.md")).unwrap();
    let blocks: Vec<&str> = readme.split("```rust\n").skip(1).map(|b| b.split("```").next().unwrap()).collect();
    assert_eq!(blocks.len(), 2);
    for b in blocks {
        let src = format!("pub struct Message {{ pub id: i64, pub subject: String }}\n{b}");
        let app = translate(vec![("ui/part.lynrs".into(), src)], "ui/pages");
        assert!(app.problems.is_empty(), "{b}\n{:?}", app.problems);
    }
}

/// Conditions that aren't on state are the server's, with any Rust in them, and leave no JavaScript in a static page.
#[test]
fn what_works_today_compiles() {
    for src in [
        "#[route(\"GET\", \"/\")]\npub fn A(req: &Request) -> Node {\n    let mut total = 0;\n    for r in rows() { if r.vip { total += r.id; } else if r.id > 9 { break; } }\n    if total > 3 { return (<p>{total}</p>); }\n    let s: String = rows().into_iter().map(|r| r.name).collect::<Vec<_>>().join(\"/\");\n    return (<p class=\"x\">{s}{req.path}</p>);\n}",
        "pub fn label(n: i64) -> Node { return (<b>{n}</b>); }\n#[route(\"GET\", \"/\")]\npub fn A() -> Node { return (<p>{label(3)}<Badge n={4} /></p>); }",
        "pub fn load() -> Result<Vec<Row>, String> { Ok(rows()) }\n#[route(\"GET\", \"/\")]\npub fn A() -> Result<Node, String> { let l = load()?; Ok(<p>{l.len()}</p>) }",
    ] {
        assert_eq!(problems(src), Vec::<String>::new(), "{src}");
    }
}
