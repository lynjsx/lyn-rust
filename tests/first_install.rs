//! What somebody does first: `lynrs new`, the steps that it prints, an account, a page for a table, a built app. The
//! commands are typed as they are printed.
#![cfg(all(feature = "sqlite", unix))]

mod common;
use common::Server;

use std::fs;
use std::os::unix::fs::{symlink, PermissionsExt};
use std::path::{Path, PathBuf};
use std::process::Command;

const LYNRS: &str = env!("CARGO_BIN_EXE_lynrs");

/// A folder of its own, with a space in its path.
fn place(name: &str) -> PathBuf {
    let dir = Path::new(env!("CARGO_TARGET_TMPDIR")).join(format!("first install {name}"));
    let _ = fs::remove_dir_all(&dir);
    fs::create_dir_all(&dir).unwrap();
    fs::canonicalize(dir).unwrap()
}

/// (the settings of whoever runs the tests are not the apps')
fn clean(cmd: &mut Command) -> &mut Command {
    for k in ["LYN_ENV", "APP_ENV", "DB_PATH", "APP_KEY", "APP_SECRET", "APP_PORT", "LYN_ADMIN_PASSWORD", "ADMIN_PASSWORD"] {
        cmd.env_remove(k);
    }
    cmd
}

/// What a command says, and whether it worked.
fn ran(cmd: &mut Command) -> (bool, String) {
    let out = clean(cmd).output().unwrap();
    (out.status.success(), format!("{}{}", String::from_utf8_lossy(&out.stdout), String::from_utf8_lossy(&out.stderr)))
}

fn lynrs(dir: &Path, args: &[&str]) -> (bool, String) {
    ran(Command::new(LYNRS).args(args).current_dir(dir))
}

fn worked(dir: &Path, args: &[&str]) -> String {
    let (fine, said) = lynrs(dir, args);
    assert!(fine, "{args:?}: {said}");
    said
}

/// The commands after "Next:", but for the last one, which serves.
fn steps(said: &str) -> String {
    let lines: Vec<&str> = said.split_once("\nNext:\n").unwrap().1.lines().take_while(|l| l.starts_with("  ")).map(str::trim).collect();
    assert!(lines.last().unwrap().ends_with(" serve"), "{said}");
    lines[..lines.len() - 1].join("\n")
}

fn serve(dir: &Path) -> Server {
    let port = common::free_port();
    Server::wait_for(clean(&mut Command::new(LYNRS)).args(["serve", "--no-hot", "--port", &port.to_string()]).current_dir(dir), port).unwrap()
}

/// Everything under a folder, by its path there.
fn files(dir: &Path) -> Vec<PathBuf> {
    let mut all: Vec<PathBuf> = fs::read_dir(dir).unwrap().flatten().flat_map(|e| if e.path().is_dir() { files(&e.path()) } else { vec![e.path()] }).collect();
    all.sort();
    all
}

/// A visitor with a browser's cookies.
struct Visitor<'a> {
    s: &'a Server,
    cookies: Vec<String>,
}

impl<'a> Visitor<'a> {
    fn new(s: &'a Server) -> Self {
        Self { s, cookies: Vec::new() }
    }

    fn ask(&mut self, method: &str, path: &str, more: &[&str], body: &str) -> (u16, String, String) {
        let cookie = format!("Cookie: {}", self.cookies.join("; "));
        let mut headers = more.to_vec();
        if !self.cookies.is_empty() {
            headers.push(&cookie);
        }
        let got = self.s.ask(method, path, &headers, body);
        for line in got.1.lines().filter(|l| l.to_ascii_lowercase().starts_with("set-cookie: ")) {
            let new = line[12..].split(';').next().unwrap().to_string();
            let name = new.split('=').next().unwrap().to_string() + "=";
            self.cookies.retain(|c| !c.starts_with(&name));
            self.cookies.push(new);
        }
        got
    }

    fn page(&mut self, path: &str) -> (u16, String, String) {
        self.ask("GET", path, &[], "")
    }

    fn call(&mut self, f: &str, args: &str) -> (u16, String) {
        let (status, _, body) = self.ask("POST", "/_lyn/rpc", &["Content-Type: application/json", "X-Lyn-Rpc: 1"], &format!(r#"{{"fn":"{f}","args":{args}}}"#));
        (status, body)
    }

    fn goes_to_login(&mut self, path: &str) {
        let (status, head, _) = self.page(path);
        assert!(status == 302 && head.to_ascii_lowercase().contains("location: /login"), "{path}: {status} {head}");
    }
}

#[test]
fn the_first_app_and_an_account_in_it() {
    let dir = place("app");
    let said = worked(&dir, &["new", "it's my shop"]);
    let app = dir.join("it's my shop");
    assert!(said.contains(&format!("cd 'it'\\''s my shop'\n  '{LYNRS}' serve\n")) || said.contains(&format!("cd 'it'\\''s my shop'\n  {LYNRS} serve\n")), "{said}");
    let (fine, at) = ran(Command::new("sh").args(["-ec", &format!("{}\npwd", steps(&said))]).current_dir(&dir));
    assert!(fine && at.trim_end() == app.to_str().unwrap(), "{at}");
    assert_eq!(fs::metadata(app.join(".env")).unwrap().permissions().mode() & 0o777, 0o600);
    let ignored = fs::read_to_string(app.join(".gitignore")).unwrap();
    assert!([".env", ".lyn-cache/", "database/*.sqlite", "/dist/", "/build/", "/target/"].iter().all(|f| ignored.lines().any(|l| l == *f)), "{ignored}");

    // A page for a table that isn't there yet, and what it prints
    let said = worked(&app, &["make:crud", "Tea", "--fields=name:string,price:float"]);
    assert!(said.contains("teas.view") && said.contains("/register") && said.contains("/tea\n"), "{said}");
    let (fine, did) = ran(Command::new("sh").args(["-ec", &steps(&said)]).current_dir(&app));
    assert!(fine && did.contains("Ran 001_create_users") && did.contains("_create_teas"), "{did}");
    let sql = said.lines().find(|l| l.contains("INSERT INTO lyn_user_roles")).unwrap().trim().replace("you@example.com", "ann@example.com");
    let open = worked(&app, &["make:crud", "note", "text:text", "--public"]);
    assert!(open.contains("Everybody can open it") && !open.contains("lyn_user_roles"), "{open}");
    let users = worked(&app, &["make:crud", "User"]);
    assert!(!users.contains(".sql"), "{users}");

    let s = serve(&app);
    s.has("/", &["<title>It S My Shop</title>"]);
    let mut ann = Visitor::new(&s);
    for path in ["/dashboard", "/tea", "/user"] {
        ann.goes_to_login(path);
    }
    assert!(ann.page("/note").0 == 200 && ann.call("save_note", r#"["","open"]"#).0 == 200);
    assert!(ann.page("/login").2.contains("autocomplete=\"username\"") && ann.page("/register").2.contains("minlength=\"8\""));
    assert_eq!((ann.call("save_tea", r#"["","Green","3"]"#).0, ann.call("delete_tea", r#"["1"]"#).0), (401, 401));

    // Signing up
    assert!(ann.call("sign_up", r#"["Ann","ann@example.com","short"]"#).1.contains("8 characters"));
    assert!(ann.call("sign_up", r#"["Ann","nobody","long enough"]"#).1.contains("isn't an email address"));
    assert!(ann.call("sign_up", r#"["  ","ann@example.com","long enough"]"#).1.contains("Give a name"));
    ann.goes_to_login("/dashboard");
    let up = ann.call("sign_up", r#"["Ann"," ann@example.com ","long enough"]"#);
    assert_eq!(up.0, 200, "{}", up.1);
    assert!(ann.page("/dashboard").2.contains("<h1>Hello, Ann</h1>"));
    let mut eve = Visitor::new(&s);
    assert_eq!(eve.call("sign_up", r#"["Eve","ANN@example.com","another one"]"#).0, 422);
    eve.goes_to_login("/dashboard");
    let wrong = eve.call("sign_in", r#"["ann@example.com","another one"]"#);
    assert_eq!(wrong, eve.call("sign_in", r#"["nobody@example.com","another one"]"#));
    assert_eq!(eve.call("sign_in", r#"["ann@example.com","long enough"]"#).0, 200);
    assert_eq!(eve.page("/dashboard").0, 200);
    eve.call("sign_out", "[]");
    eve.goes_to_login("/dashboard");

    // The account isn't let in before it has the role that make:crud names, and is with it
    for path in ["/tea", "/user"] {
        let (status, _, body) = ann.page(path);
        assert!(status == 403 && body.contains(".view</code>"), "{path}: {status} {body}");
        let far = ann.ask("GET", path, &["X-Forwarded-For: 203.0.113.9"], "");
        assert!(far.0 == 403 && !far.2.contains(".view"), "{path}: {}", far.2);
    }
    assert_eq!((ann.call("save_tea", r#"["","Green","3"]"#).0, ann.call("delete_user", r#"["1"]"#).0), (403, 403));
    let done = s.ask("POST", "/_lyn/studio/api/db/query", &["Content-Type: application/json", "X-Lyn-Studio: 1"], &format!(r#"{{"sql":{},"allowWrite":true}}"#, lyn::Json::from(sql.as_str()).to_json_string()));
    assert_eq!(done.0, 200, "{}", done.2);
    assert_eq!((ann.page("/tea").0, ann.page("/user").0, ann.call("save_tea", r#"["","Green","3"]"#).0), (200, 200, 200));
    assert!(ann.page("/tea").2.contains("<title>Teas</title>"));
}

/// Every page and function of the saas app wants a sign-in, and keeps to the account's own rows.
#[test]
fn the_saas_app() {
    let dir = place("saas");
    worked(&dir, &["new", "saas", "--saas"]);
    let s = serve(&dir.join("saas"));
    let (mut ann, mut bob) = (Visitor::new(&s), Visitor::new(&s));
    for path in ["/dashboard", "/projects", "/settings"] {
        ann.goes_to_login(path);
    }
    for (f, args) in [("add_project", r#"["x"]"#), ("remove_project", "[1]"), ("save_name", r#"["x"]"#)] {
        assert_eq!(ann.call(f, args).0, 401, "{f}");
    }
    assert_eq!(ann.call("sign_up", r#"["Ann","ann@example.com","long enough"]"#).0, 200);
    assert_eq!(bob.call("sign_up", r#"["Bob","bob@example.com","long enough"]"#).0, 200);
    assert!(ann.call("add_project", r#"["Teapots"]"#).1.contains("Teapots") && ann.call("add_project", r#"[" "]"#).0 == 422);
    assert_eq!(bob.call("remove_project", "[1]"), (200, r#"{"ok":true,"result":[]}"#.into()));
    assert!(!bob.page("/projects").2.contains("Teapots") && ann.page("/projects").2.contains("Teapots"));
    assert_eq!((ann.call("save_name", r#"["Anna"]"#).0, ann.call("save_name", r#"[""]"#).0), (200, 422));
    assert!(ann.page("/settings").2.contains("Anna") && bob.page("/settings").2.contains("Bob"));
    assert!(ann.page("/dashboard").2.contains("href=\"/projects\""));
}

/// `lynrs build`: production when nothing says otherwise, only what it knows on its command line, and a moved app is built again.
#[test]
fn the_built_app() {
    let dir = place("built");
    worked(&dir, &["new", "shop", "--minimal"]);
    let app = dir.join("moved shop");
    worked(&dir.join("shop"), &["check", "--full"]);
    fs::rename(dir.join("shop"), &app).unwrap();
    let said = worked(&app, &["build"]);
    assert!(said.contains("Built ") && said.contains("runs as in production"), "{said}");
    let program = app.join("dist/app");
    let env = fs::read_to_string(app.join(".env")).unwrap();
    let key = env.lines().find(|l| l.starts_with("APP_KEY=")).unwrap();
    fs::write(app.join(".env"), format!("{key}\n")).unwrap();
    let start = |more: &[(&str, &str)]| {
        let port = common::free_port();
        Server::wait_for(clean(&mut Command::new(&program)).args(["--port", &port.to_string()]).envs(more.iter().copied()).current_dir(&app), port).unwrap()
    };
    let s = start(&[]);
    s.has("/", &["Hello, Lyn!"]);
    assert!(s.ask("GET", "/_lyn/studio", &[], "").0 >= 403 && s.ask("GET", "/_lyn/admin", &[], "").0 == 403);
    drop(s);
    assert_eq!(start(&[("APP_ENV", "development")]).ask("GET", "/_lyn/studio", &[], "").0, 200);
    fs::write(app.join(".env"), "").unwrap();
    let (fine, said) = ran(Command::new(&program).current_dir(&app));
    assert!(!fine && said.contains("APP_KEY") && said.contains("unless LYN_ENV or APP_ENV"), "{said}");
    for (words, why) in [(&["migrat"][..], "Unknown command: migrat. "), (&["--prot", "80"], "Unknown option --prot. There are --host and --port"), (&["--host=x", "oops"], "Unknown option oops")] {
        let (fine, said) = ran(Command::new(&program).args(words).current_dir(&app));
        assert!(!fine && said.contains(why), "{words:?}: {said}");
    }
}

#[test]
fn what_is_refused_writes_nothing() {
    let dir = place("refused");
    for (args, why) in [
        (&["make:cruud", "Tea"][..], "Unknown command: make:cruud. There are new, serve, "),
        (&["new", "x", "--sass"], "Unknown option --sass for lynrs new. There are --minimal, --api, --saas"),
        (&["new", "x", "--api", "--saas"], "Choose one of --api, --saas"),
        (&["new"], "Usage: lynrs new"),
    ] {
        let (fine, said) = lynrs(&dir, args);
        assert!(!fine && said.contains(why), "{args:?}: {said}");
    }
    for args in ["check", "test", "serve", "dev", "build", "list", "cache", "clear", "migrate", "migrate:status", "migrate:rollback", "queue:work", "schedule:list", "split:plan", "make Card", "make:page card", "make:migration teas", "make:crud Tea", "ui:add Modal", "ui:add --all"] {
        let (fine, said) = lynrs(&dir, &args.split(' ').collect::<Vec<_>>());
        assert!(!fine && said.contains(&format!("There is no lyn.json in {} or above: ", dir.display())) && said.contains(" new my-app makes an app"), "{args}: {said}");
    }
    assert!(lynrs(&dir, &["migrate", "nowhere"]).1.contains("there is no nowhere"));
    assert_eq!(files(&dir), Vec::<PathBuf>::new());

    worked(&dir, &["new", "app", "--minimal"]);
    let app = dir.join("app");
    let before = files(&app);
    for (args, why) in [
        (&["serve", "--port=abc"][..], "--port needs a number from 1 to 65535"),
        (&["make:crud", "Tea", "--fields"], "--fields needs a value"),
        (&["make:crud", "Tea", "--fields=a:money"], "there is no type \"money\" (string, text, int, float, bool, date)"),
        (&["make:crud", "Tea", "--auth", "--public"], "choose one of --public"),
        (&["make:page", "../tea"], "can't be a name"),
        (&["make:page", "index"], "is already there"),
        (&["make:migration", "create_teas", "a:money"], "there is no type"),
        (&["ui:add"], "Usage: lynrs ui:add"),
    ] {
        let (fine, said) = lynrs(&app, args);
        assert!(!fine && said.contains(why), "{args:?}: {said}");
    }
    assert_eq!(files(&app), before);
    // A folder that has files is somebody's; one that has a repository only is a new one
    assert!(lynrs(&dir, &["new", "app"]).1.contains("is not empty"));
    fs::create_dir_all(dir.join("cloned/.git")).unwrap();
    worked(&dir.join("cloned"), &["new", ".", "--minimal"]);
    fs::write(dir.join("cloned/.env"), "APP_KEY=old\n").unwrap();
    fs::set_permissions(dir.join("cloned/.env"), fs::Permissions::from_mode(0o644)).unwrap();
    worked(&dir.join("cloned"), &["new", ".", "--minimal", "--force"]);
    assert_eq!(fs::metadata(dir.join("cloned/.env")).unwrap().permissions().mode() & 0o777, 0o600);
}

#[test]
fn the_generators() {
    let dir = place("generators");
    worked(&dir, &["new", "app", "--minimal"]);
    let app = dir.join("app");
    let there = |f: &str| app.join(f).is_file();
    // From a folder inside the app, too
    let said = worked(&app.join("ui/pages"), &["make:page", "shop/cart", "--island"]);
    assert!(there("ui/pages/shop/cart.lynrs") && said.contains("/shop/cart\n"), "{said}");
    worked(&app, &["make:component", "Cards/Offer"]);
    assert!(there("ui/components/Cards/Offer.lynrs"));
    fs::create_dir_all(app.join("ui/billing")).unwrap();
    worked(&app, &["make", "billing/Invoice"]);
    assert!(there("ui/billing/Invoice.lynrs"), "a team's own folder");
    let said = worked(&app, &["ui:add", "--all"]);
    assert!(said.contains("  + ") && worked(&app, &["ui:add", "--all"]).lines().all(|l| l.ends_with("(kept)")));

    // Migrations made one after the other run in that order
    worked(&app, &["make:migration", "create_pots", "size:int"]);
    worked(&app, &["make:migration", "add_colour_to_pots"]);
    let said = worked(&app, &["make:crud", "Tea", "name"]);
    assert!(said.contains("This app has no sign-in"), "{said}");
    let mut names: Vec<String> = fs::read_dir(app.join("database/migrations")).unwrap().flatten().map(|e| e.file_name().to_string_lossy().into_owned()).filter(|n| n != ".gitkeep").collect();
    names.sort();
    assert_eq!(names.iter().map(|n| &n[17..]).collect::<Vec<_>>(), ["_create_pots.sql", "_add_colour_to_pots.sql", "_create_teas.sql"], "{names:?}");
    assert!(fs::read_to_string(app.join("database/migrations").join(&names[0])).unwrap().contains("size INTEGER NOT NULL"));
    assert_eq!(worked(&app, &["migrate"]).matches("Ran ").count(), 3);
    assert!(worked(&app, &["migrate:rollback"]).contains("Rolled back"));
    worked(&app, &["check", "--full"]);

    // rustc's hint says which name it means
    let page = app.join("ui/pages/index.lynrs");
    fs::write(&page, "pub fn greet(name: &str) -> String {\n    let name = nam.trim();\n    name.to_string()\n}\n\npub fn Index() -> Node {\n    return (<p>{greet(\"a\")}</p>);\n}\n").unwrap();
    let (fine, said) = lynrs(&app, &["check", "--full"]);
    assert!(!fine && said.contains("with a similar name exists: name"), "{said}");
}

/// A link to the command works from another folder, and leaves nothing at home.
#[test]
fn a_link_to_the_command() {
    let dir = place("link");
    fs::create_dir_all(dir.join("home")).unwrap();
    fs::create_dir_all(dir.join("bin")).unwrap();
    symlink(LYNRS, dir.join("bin/lynrs")).unwrap();
    let path = format!("{}:{}", dir.join("bin").display(), std::env::var("PATH").unwrap());
    let (fine, said) = ran(Command::new("lynrs").args(["new", "app"]).env("PATH", &path).env("HOME", dir.join("home")).current_dir(&dir));
    assert!(fine && said.contains("\n  cd app\n  lynrs serve\n"), "{said}");
    assert_eq!(files(&dir.join("home")), Vec::<PathBuf>::new());
    let (fine, said) = ran(Command::new("sh").args(["-ec", &format!("{}\nlynrs check", steps(&said))]).env("PATH", &path).current_dir(&dir));
    assert!(fine && said.contains("0 problems"), "{said}");
}
