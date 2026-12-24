//! `lynrs serve`, `build` and `migrate` in this process, so that what they run is measured too: the `--split`
//! supervisor that starts a service again, an app that ends, and what stops them before they start.
#![cfg(unix)]

mod common;

use std::io::Write;
use std::path::Path;
use std::process::Command;
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use lyn::native::run::{self, ServeOptions};

/// What `lynrs` says, as another thread sees it while it says it.
#[derive(Clone, Default)]
struct Said(Arc<Mutex<Vec<u8>>>);

impl Write for Said {
    fn write(&mut self, b: &[u8]) -> std::io::Result<usize> {
        self.0.lock().unwrap().extend_from_slice(b);
        Ok(b.len())
    }
    fn flush(&mut self) -> std::io::Result<()> {
        Ok(())
    }
}

impl Said {
    fn text(&self) -> String {
        String::from_utf8_lossy(&self.0.lock().unwrap()).into_owned()
    }
    fn wait_for(&self, what: &str, seconds: u64) -> String {
        let until = Instant::now() + Duration::from_secs(seconds);
        while !self.text().contains(what) {
            assert!(Instant::now() < until, "no {what:?} in:\n{}", self.text());
            std::thread::sleep(Duration::from_millis(50));
        }
        self.text()
    }
}

/// The tests that write the .env of tests/accounts_app, one at a time; and those that serve examples/site.
#[cfg(feature = "sqlite")]
static ACCOUNTS: Mutex<()> = Mutex::new(());
static SITE: Mutex<()> = Mutex::new(());

/// The processes of this test that serve on `port`.
fn serving(port: u16) -> Vec<String> {
    let out = Command::new("pgrep").args(["-P", &std::process::id().to_string(), "-f", "--", &format!("--port {port}( |$)")]).output().unwrap();
    String::from_utf8_lossy(&out.stdout).split_whitespace().map(str::to_string).collect()
}

fn answers(port: u16) -> bool {
    std::net::TcpStream::connect(("127.0.0.1", port)).is_ok()
}

fn project(name: &str, files: &[(&str, &str)]) -> std::path::PathBuf {
    let dir = Path::new(env!("CARGO_TARGET_TMPDIR")).join(name);
    let _ = std::fs::remove_dir_all(&dir);
    for (path, text) in files {
        std::fs::create_dir_all(dir.join(path).parent().unwrap()).unwrap();
        std::fs::write(dir.join(path), text).unwrap();
    }
    dir
}

/// `lynrs serve --split`: a service whose process ends is started again; when the app ends, so does `lynrs serve`.
#[test]
#[cfg(feature = "sqlite")]
fn the_split_supervisor_starts_a_service_again() {
    let _one = ACCOUNTS.lock().unwrap_or_else(|e| e.into_inner());
    let (dir, _) = common::program("tests/accounts_app");
    let env = format!("APP_SECRET=0123456789abcdef0123456789abcdef\nDB_PATH={}/split-edges.db\nINTERNAL_SERVICE_KEY=5b1d0c3e9a7f42e6b8d1c0a9f3e7b5d25b1d0c3e9a7f42e6b8d1c0a9f3e7b5d2\n", env!("CARGO_TARGET_TMPDIR"));
    std::fs::write(dir.join(".env"), &env).unwrap();
    let port = common::free_ports(1);
    let said = Said::default();
    let mut out = said.clone();
    let d = dir.clone();
    let serve = std::thread::spawn(move || {
        run::serve(&d, &ServeOptions { host: "127.0.0.1".into(), port: Some(port.to_string()), hot: false, split: Some(1) }, &mut out)
    });
    let until = Instant::now() + Duration::from_secs(300);
    while !said.text().contains("[lynrs] split:") {
        assert!(Instant::now() < until && !serve.is_finished(), "{:?}\n{}", serve.is_finished(), said.text());
        std::thread::sleep(Duration::from_millis(50));
    }
    let until = Instant::now() + Duration::from_secs(60);
    while !answers(port) {
        assert!(Instant::now() < until, "the app doesn't answer:\n{}", said.text());
        std::thread::sleep(Duration::from_millis(50));
    }
    // The service's process ends: it is said, and it is started again (after a second, as it ended soon after it started)
    let worker = serving(port + 1);
    assert_eq!(worker.len(), 1, "{worker:?}\n{}", said.text());
    assert!(Command::new("kill").args(["-9", &worker[0]]).status().unwrap().success());
    said.wait_for(&format!("on port {} ended", port + 1), 20);
    let until = Instant::now() + Duration::from_secs(30);
    while serving(port + 1).iter().all(|p| *p == worker[0]) || !answers(port + 1) {
        assert!(Instant::now() < until, "the service isn't started again:\n{}", said.text());
        std::thread::sleep(Duration::from_millis(100));
    }
    // ... and when its program can't be started again, that is said, and the rest goes on
    let restarted = serving(port + 1);
    let named = format!("app-running-{}-", std::process::id());
    let mut all = std::fs::read_dir(Path::new(dir).join(".lyn-cache/app/target/debug")).unwrap().flatten().map(|e| e.path());
    let program = all.find(|p| p.file_name().unwrap().to_string_lossy().starts_with(&named)).expect("the copy that runs");
    let kept = program.with_file_name("kept");
    std::fs::rename(&program, &kept).unwrap();
    assert!(Command::new("kill").args(["-9", &restarted[0]]).status().unwrap().success());
    said.wait_for("[lynrs] could not start", 30);
    std::fs::rename(&kept, &program).unwrap();
    assert!(answers(port));
    // The app ends: lynrs serve says so and ends, with the service's processes
    let app = serving(port);
    assert_eq!(app.len(), 1, "{app:?}");
    assert!(Command::new("kill").args(["-9", &app[0]]).status().unwrap().success());
    assert_eq!(serve.join().unwrap(), Ok(1));
    assert!(said.text().contains("[lynrs] the app ended"), "{}", said.text());
    let until = Instant::now() + Duration::from_secs(10);
    while answers(port + 1) {
        assert!(Instant::now() < until, "a service goes on without lynrs");
        std::thread::sleep(Duration::from_millis(50));
    }
    let _ = std::fs::remove_file(dir.join(".env"));
}

/// A service that ends while it starts: `lynrs serve --split` says so, and starts nothing.
#[test]
#[cfg(feature = "sqlite")]
fn a_service_that_ends_while_it_starts() {
    let _one = ACCOUNTS.lock().unwrap_or_else(|e| e.into_inner());
    let (dir, _) = common::program("tests/accounts_app");
    // (a database that can't be opened: the service's process ends at once)
    std::fs::write(dir.join(".env"), "APP_SECRET=0123456789abcdef0123456789abcdef\nDB_PATH=/\n").unwrap();
    let port = common::free_ports(1);
    let mut out = Vec::new();
    let r = run::serve(dir, &ServeOptions { host: "127.0.0.1".into(), port: Some(port.to_string()), hot: false, split: Some(1) }, &mut out);
    let _ = std::fs::remove_file(dir.join(".env"));
    assert_eq!(r, Err("service reports ended while it started".into()), "{}", String::from_utf8_lossy(&out));
}

/// `lynrs build`: one optimized program, in the folder it is given. (A release build of lyn-rust: run by the coverage
/// job, `cargo test -- --ignored` here.)
#[test]
#[ignore = "builds lyn-rust optimized; CI's coverage job runs it"]
fn build_makes_one_program() {
    let dir = project("edges-build", &[("lyn.json", "{}"), ("ui/pages/index.lynrs", "pub fn Index() -> Node {\n    return (<p>built</p>);\n}\n")]);
    let mut out = Vec::new();
    assert_eq!(run::build(&dir, Path::new("dist"), &mut out), Ok(0), "{}", String::from_utf8_lossy(&out));
    let exe = dir.join("dist").join(format!("app{}", std::env::consts::EXE_SUFFIX));
    assert!(exe.is_file() && String::from_utf8_lossy(&out).contains("Built "));
    // ... and a command of the app, when the app doesn't build: said, and 1
    let bad = project("edges-command", &[("lyn.json", "{}"), ("ui/pages/index.lynrs", "pub fn Index() -> Node {\n    return (<div html={x}><span>bad</span></div>);\n}\n")]);
    let mut out = Vec::new();
    assert_eq!(run::command(&bad, &["queue:work".into()], &mut out), Ok(1));
}

/// What stops `serve`, `build` and `migrate` before they start, and `--split` of an app without services.
#[test]
fn serve_build_and_migrate_say_what_is_wrong() {
    let page = ("ui/pages/index.lynrs", "pub fn Index() -> Node {\n    return (<p>hi</p>);\n}\n");
    let bad = ("ui/pages/index.lynrs", "pub fn Index() -> Node {\n    return (<div html={x}><span>bad</span></div>);\n}\n");
    let quiet = |dir: &Path, opts: ServeOptions| {
        let mut out = Vec::new();
        let r = run::serve(dir, &opts, &mut out);
        (r, String::from_utf8_lossy(&out).into_owned())
    };
    let opts = |port: &str, split: Option<usize>| ServeOptions { host: "127.0.0.1".into(), port: Some(port.into()), hot: false, split };

    // A page with Lyn's error: not served, and not built
    let dir = project("edges-bad", &[("lyn.json", "{}"), bad]);
    let (r, said) = quiet(&dir, opts("0", None));
    assert!(r == Ok(1) && said.contains("LYNRS002"), "{r:?} {said}");
    let mut out = Vec::new();
    assert_eq!(run::build(&dir, Path::new("dist"), &mut out), Ok(1));
    assert!(String::from_utf8_lossy(&out).contains("LYNRS002"));
    // No pages at all, or a setup file that isn't there
    let dir = project("edges-empty", &[("lyn.json", "{}")]);
    let mut out = Vec::new();
    assert_eq!(run::build(&dir, Path::new("dist"), &mut out), Ok(1));
    assert!(String::from_utf8_lossy(&out).contains("there are no .lynrs or .lrs files"));
    let dir = project("edges-setup", &[("lyn.json", r#"{ "bootstrap": "setup.rs" }"#), page]);
    let mut out = Vec::new();
    assert_eq!(run::build(&dir, Path::new("dist"), &mut out), Ok(1));
    assert!(String::from_utf8_lossy(&out).contains("which isn't there"), "{}", String::from_utf8_lossy(&out));
    // In production, without a secret: nothing starts
    let dir = project("edges-production", &[("lyn.json", "{}"), (".env", "APP_ENV=production\n"), page]);
    let (r, _) = quiet(&dir, opts("0", None));
    assert!(r.is_err(), "{r:?}");
    // Nothing to migrate
    let dir = project("edges-migrate", &[("lyn.json", "{}"), page]);
    let mut out = Vec::new();
    assert_eq!(run::migrate(&dir, "migrate", &mut out), Ok(0));
    assert!(String::from_utf8_lossy(&out).contains("There are no .sql files"));

    // --split of an app without services: one process. (An app that can't take its port ends at once.)
    let site = SITE.lock().unwrap_or_else(|e| e.into_inner());
    let (dir, _) = common::program("examples/site");
    let (r, said) = quiet(dir, opts("not-a-port", Some(1)));
    assert!(said.contains("no function has #[service"), "{said}");
    assert!(said.contains("[lynrs] the app ended") && r.as_ref().is_ok_and(|c| *c != 0), "{r:?} {said}");
    drop(site);
    // ... and of one with services, a port that isn't a number
    #[cfg(feature = "sqlite")]
    {
        let _one = ACCOUNTS.lock().unwrap_or_else(|e| e.into_inner());
        let (dir, _) = common::program("tests/accounts_app");
        let (r, _) = quiet(dir, opts("not-a-port", Some(1)));
        assert_eq!(r, Err("--port needs a number".into()));
    }
}

/// A page of the server on `port`, or nothing while it starts.
fn get(port: u16, path: &str) -> String {
    use std::io::Read;
    let mut text = Vec::new();
    if let Ok(mut c) = std::net::TcpStream::connect(("127.0.0.1", port)) {
        let _ = c.set_read_timeout(Some(Duration::from_secs(30)));
        let _ = write!(c, "GET {path} HTTP/1.1\r\nHost: localhost\r\nConnection: close\r\n\r\n").and_then(|_| c.read_to_end(&mut text));
    }
    String::from_utf8_lossy(&text).into_owned()
}

/// `lynrs serve` with hot reload: a change that doesn't build is said, and the app that runs goes on; when the app ends
/// with an error, so does `lynrs serve`.
#[test]
fn hot_serve_keeps_the_app_while_a_change_doesnt_build() {
    let _one = SITE.lock().unwrap_or_else(|e| e.into_inner());
    let (dir, _) = common::program("examples/site");
    let port = common::free_port();
    let said = Said::default();
    let mut out = said.clone();
    let d = dir.clone();
    let serve = std::thread::spawn(move || run::serve(&d, &ServeOptions { host: "127.0.0.1".into(), port: Some(port.to_string()), hot: true, split: None }, &mut out).inspect_err(|e| drop(writeln!(out, "{e}"))));
    let until = Instant::now() + Duration::from_secs(300);
    while !answers(port) {
        assert!(Instant::now() < until && !serve.is_finished(), "the app doesn't answer:\n{}", said.text());
        std::thread::sleep(Duration::from_millis(50));
    }
    // The other extension: the page keeps its address, and a change to it is seen
    let (old, page) = (dir.join("ui/pages/about.lynrs"), dir.join("ui/pages/about.lrs"));
    let before = std::fs::read_to_string(&old).unwrap();
    assert!(before.contains("<h1>"));
    std::fs::rename(&old, &page).unwrap();
    std::fs::write(&page, before.replacen("<h1>", "<h1>Renamed ", 1)).unwrap();
    let until = Instant::now() + Duration::from_secs(120);
    while !get(port, "/about").contains("<h1>Renamed ") {
        assert!(Instant::now() < until && !serve.is_finished(), "{}\n{}", get(port, "/about"), said.text());
        std::thread::sleep(Duration::from_millis(100));
    }
    std::fs::write(&page, format!("{before}\npub fn Broken() -> Node {{\n    return (<div html={{x}}><span>bad</span></div>);\n}}\n")).unwrap();
    assert!(said.wait_for("not rebuilt: the app's pages show this until it is fixed", 60).contains("ui/pages/about.lrs:"));
    assert!(answers(port));
    // (killed while the change is still there, so that nothing is built again in between)
    let app = serving(port);
    assert_eq!(app.len(), 1, "{app:?}");
    assert!(Command::new("kill").args(["-9", &app[0]]).status().unwrap().success());
    let ended = serve.join().unwrap();
    std::fs::remove_file(&page).unwrap();
    std::fs::write(&old, &before).unwrap();
    assert_eq!(ended, Ok(1), "{}", said.text());
}

/// Cargo that fails without saying why in its messages: what it wrote on stderr is the error.
#[test]
fn a_cargo_that_fails_on_its_own_is_said() {
    let dir = project("edges-cargo", &[("lyn.json", "{}"), ("ui/pages/index.lynrs", "pub fn Index() -> Node {\n    return (<p>hi</p>);\n}\n")]);
    let cargo = dir.join("cargo.sh");
    std::fs::write(&cargo, "#!/bin/sh\necho 'cargo broke' >&2\nexit 101\n").unwrap();
    assert!(Command::new("chmod").arg("755").arg(&cargo).status().unwrap().success());
    let out = Command::new(env!("CARGO_BIN_EXE_lynrs")).current_dir(&dir).args(["check", "--full"]).env("CARGO", &cargo).output().unwrap();
    let said = format!("{}{}", String::from_utf8_lossy(&out.stdout), String::from_utf8_lossy(&out.stderr));
    assert!(!out.status.success() && said.contains("cargo broke"), "{said}");
}

/// A lyn-rust checkout that LYN_RUST_ROOT names and isn't one: said before anything is built.
#[test]
fn a_wrong_lyn_rust_root_is_said() {
    let dir = project("edges-root", &[("lyn.json", "{}"), ("ui/pages/index.lynrs", "pub fn Index() -> Node {\n    return (<p>hi</p>);\n}\n")]);
    let out = Command::new(env!("CARGO_BIN_EXE_lynrs")).current_dir(&dir).arg("build").env("LYN_RUST_ROOT", dir.join("nowhere")).output().unwrap();
    let said = format!("{}{}", String::from_utf8_lossy(&out.stdout), String::from_utf8_lossy(&out.stderr));
    assert!(!out.status.success() && said.contains("isn't a lyn-rust checkout"), "{said}");
}
