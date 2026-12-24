//! An app of this repository as its users have it: built by `lynrs` and run.
#![allow(dead_code)]

use std::collections::hash_map::RandomState;
use std::collections::{BTreeSet, HashMap};
use std::hash::{BuildHasher, Hasher};
use std::io::{Read, Write};
use std::net::TcpStream;
use std::path::{Path, PathBuf};
use std::process::{Child, Command, Stdio};
use std::sync::Mutex;
use std::time::{Duration, Instant};

use lyn::compiler::LynConfig;
use lyn::native::run::Builder;

/// The app as a program, built once: a copy of its folder, and a copy of the program. (On macOS Cargo removes its own and
/// copies it there anew each time that it runs, as `lynrs serve` does in this folder in some tests.)
pub fn program(app: &'static str) -> &'static (PathBuf, PathBuf) {
    static APPS: Mutex<Option<HashMap<&'static str, &'static (PathBuf, PathBuf)>>> = Mutex::new(None);
    let mut apps = APPS.lock().unwrap_or_else(|e| e.into_inner());
    let apps = apps.get_or_insert_with(HashMap::new);
    if let Some(p) = apps.get(app) {
        return p;
    }
    let dir = Path::new(env!("CARGO_TARGET_TMPDIR")).join(app.rsplit('/').next().unwrap());
    if let Ok(list) = std::fs::read_dir(&dir) {
        for e in list.flatten().filter(|e| e.file_name() != ".lyn-cache") {
            let _ = if e.path().is_dir() { std::fs::remove_dir_all(e.path()) } else { std::fs::remove_file(e.path()) };
        }
    }
    copy(&Path::new(env!("CARGO_MANIFEST_DIR")).join(app), &dir);
    let exe = Builder::new(&dir, false).and_then(|b| b.build(&LynConfig::load(&dir))).unwrap_or_else(|e| panic!("{app} doesn't build:\n{e}"));
    let own = dir.with_extension("program");
    let _ = std::fs::remove_file(&own);
    std::fs::copy(exe, &own).unwrap();
    let built = Box::leak(Box::new((dir, own)));
    apps.insert(app, built);
    built
}

pub fn copy(from: &Path, to: &Path) {
    std::fs::create_dir_all(to).unwrap();
    for e in std::fs::read_dir(from).unwrap().flatten() {
        let name = e.file_name();
        if name.to_string_lossy().starts_with('.') || name.to_string_lossy().contains(".db") || name == "data" {
            continue;
        }
        if e.path().is_dir() {
            copy(&e.path(), &to.join(name));
        } else {
            std::fs::copy(e.path(), to.join(name)).unwrap();
        }
    }
}

/// The app in a folder of this test's own, with this `.env`, and its program.
pub fn app_in(app: &'static str, folder: &str, env: &str) -> (PathBuf, &'static Path) {
    let (from, exe) = program(app);
    let dir = Path::new(env!("CARGO_TARGET_TMPDIR")).join(folder);
    let _ = std::fs::remove_dir_all(&dir);
    copy(from, &dir);
    std::fs::write(dir.join(".env"), env).unwrap();
    (dir, exe)
}

/// The cases of `tests/js`, which are lyn-php's files as they are (but for areas.js, crud.js and live.js), in a folder of their own: `changes` says where this
/// port's words are others, (file, what it says, what it says here). Each is somewhere in its file, or it was changed there.
/// None: there is no Node here (GitHub's systems have it).
pub fn cases_of_pages(folder: &str, changes: &[(&str, &str, &str)]) -> Option<PathBuf> {
    if Command::new("node").arg("--version").output().is_err() {
        assert!(std::env::var_os("CI").is_none(), "CI has Node");
        eprintln!("skipped: there is no node");
        return None;
    }
    let (from, dir) = (Path::new(env!("CARGO_MANIFEST_DIR")).join("tests/js"), Path::new(env!("CARGO_TARGET_TMPDIR")).join(folder));
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).unwrap();
    for e in std::fs::read_dir(from).unwrap().flatten() {
        let name = e.file_name().into_string().unwrap();
        let mut code = std::fs::read_to_string(e.path()).unwrap();
        for (_, theirs, ours) in changes.iter().filter(|(file, ..)| *file == name) {
            assert!(code.contains(theirs), "{name} says no more: {theirs}");
            code = code.replace(theirs, ours);
        }
        std::fs::write(dir.join(name), code).unwrap();
    }
    Some(dir)
}

/// jsdom, a browser's own rules for reading HTML (`npm ci --ignore-scripts`); CI has it.
pub fn has_jsdom() -> bool {
    let there = Path::new(env!("CARGO_MANIFEST_DIR")).join("node_modules/jsdom").is_dir();
    assert!(there || std::env::var_os("CI").is_none(), "CI has jsdom: npm ci --ignore-scripts");
    if !there {
        eprintln!("without jsdom: npm ci --ignore-scripts");
    }
    there
}

/// Runs a script of `cases_of_pages`: whether it went well, and what it printed.
pub fn node(dir: &Path, args: &[&str], env: &[(&str, &str)]) -> (bool, String) {
    let modules = Path::new(env!("CARGO_MANIFEST_DIR")).join("node_modules");
    let out = Command::new("node").current_dir(dir).args(args).env("NODE_PATH", modules).envs(env.iter().copied()).output().unwrap();
    (out.status.success(), format!("{}{}", String::from_utf8_lossy(&out.stdout), String::from_utf8_lossy(&out.stderr)))
}

pub fn free_port() -> u16 {
    free_ports(0)
}

/// A free port with `more` free ones after it. None of those that the system gives to whoever asks for any: on macOS it gives
/// them one after the other, so another program that takes the next one too gets one that was just given to a test. And none
/// that another test of this program has: until its server listens the port looks free, and then the wrong app answers.
/// (Asked by connecting: on macOS a program that another test starts at that moment can inherit a socket that listens here,
/// and then the port is in use for as long as that program runs.)
pub fn free_ports(more: u16) -> u16 {
    let random = || 10_000 + (RandomState::new().build_hasher().finish() % 20_000) as u16;
    static GIVEN: Mutex<BTreeSet<u16>> = Mutex::new(BTreeSet::new());
    let mut given = GIVEN.lock().unwrap_or_else(|e| e.into_inner());
    let free = |p: &u16| (*p..=p + more).all(|p| !given.contains(&p) && TcpStream::connect(("127.0.0.1", p)).is_err());
    let first = (0..500).map(|_| random()).find(free).expect("free ports in a row");
    given.extend(first..=first + more);
    first
}

pub struct Server {
    pub port: u16,
    child: Child,
}

impl Drop for Server {
    fn drop(&mut self) {
        // An app ends when its stdin does (as under `lynrs serve`), and then writes what tests/coverage.mjs reads
        if self.child.stdin.take().is_some() {
            let until = Instant::now() + Duration::from_secs(5);
            while Instant::now() < until && self.runs() {
                std::thread::sleep(Duration::from_millis(10));
            }
        }
        let _ = self.child.kill();
        let _ = self.child.wait();
    }
}

impl Server {
    pub fn start(app: &'static str, env: &[(&str, &str)]) -> Self {
        Self::start_as(app, env, &Stdio::inherit)
    }

    /// The same, with what the app says in the terminal in a file.
    pub fn start_logged(app: &'static str, env: &[(&str, &str)], log: &Path) -> Self {
        Self::start_as(app, env, &|| std::fs::File::create(log).unwrap().into())
    }

    fn start_as(app: &'static str, env: &[(&str, &str)], terminal: &dyn Fn() -> Stdio) -> Self {
        let (dir, exe) = program(app);
        for _ in 0..5 {
            if let Some(s) = Self::try_start(dir, exe, env, terminal()) {
                return s;
            }
        }
        panic!("the app didn't start");
    }

    fn try_start(dir: &Path, exe: &Path, env: &[(&str, &str)], terminal: Stdio) -> Option<Self> {
        let port = free_port();
        let mut cmd = Command::new(exe);
        cmd.current_dir(dir).args(["--port", &port.to_string(), "--supervised"]).stdin(Stdio::piped()).stdout(Stdio::piped()).stderr(terminal);
        for k in ["LYN_ENV", "APP_ENV", "LYN_ADMIN_PASSWORD", "ADMIN_PASSWORD"] {
            cmd.env_remove(k);
        }
        Self::wait_for(cmd.envs(env.iter().copied()), port) // (None: the port was taken)
    }

    /// The app in a folder of its own.
    pub fn start_in(dir: &Path, exe: &Path, env: &[(&str, &str)]) -> Self {
        (0..5).find_map(|_| Self::try_start(dir, exe, env, Stdio::inherit())).expect("the app starts")
    }

    /// Runs a command that serves on a port, and waits until it does.
    pub fn wait_for(cmd: &mut Command, port: u16) -> Option<Self> {
        let mut s = Server { port, child: cmd.spawn().unwrap() };
        // An app says its address right before it listens there. Until then somebody else may answer: the port was free a moment
        // ago, and other tests on this computer look for one too
        if let Some(out) = s.child.stdout.take() {
            let (tx, rx) = std::sync::mpsc::channel();
            std::thread::spawn(move || {
                for line in std::io::BufRead::lines(std::io::BufReader::new(out)).map_while(Result::ok) {
                    if line.contains(&format!(":{port}")) {
                        let _ = tx.send(());
                    }
                }
            });
            if rx.recv_timeout(Duration::from_secs(400)).is_err() {
                return None;
            }
        }
        // (`lynrs serve` builds the app first, on GitHub's macOS beside other builds)
        let until = Instant::now() + Duration::from_secs(400);
        while Instant::now() < until {
            std::thread::sleep(Duration::from_millis(30));
            if !s.runs() {
                return None;
            }
            if TcpStream::connect(("127.0.0.1", port)).is_ok() {
                std::thread::sleep(Duration::from_millis(30));
                return s.runs().then_some(s); // (it could be another program that answers there)
            }
        }
        None
    }

    pub fn id(&self) -> u32 {
        self.child.id()
    }

    pub fn runs(&mut self) -> bool {
        self.child.try_wait().unwrap().is_none()
    }

    /// The status, the headers and the body.
    pub fn ask(&self, method: &str, path: &str, headers: &[&str], body: &str) -> (u16, String, String) {
        let mut s = TcpStream::connect(("127.0.0.1", self.port)).unwrap();
        let host = if headers.iter().any(|h| h.starts_with("Host:")) { String::new() } else { format!("Host: 127.0.0.1:{}\r\n", self.port) };
        let more: String = headers.iter().map(|h| format!("{h}\r\n")).collect();
        // (at once: in pieces, a server that has answered already may be gone before the last one)
        s.write_all(format!("{method} {path} HTTP/1.1\r\n{host}{more}Content-Length: {}\r\nConnection: close\r\n\r\n{body}", body.len()).as_bytes()).unwrap();
        let mut all = Vec::new();
        s.read_to_end(&mut all).unwrap_or_else(|e| panic!("{method} {path}: {e}, after {:?}", String::from_utf8_lossy(&all)));
        let all = String::from_utf8_lossy(&all).into_owned();
        let (head, body) = all.split_once("\r\n\r\n").unwrap_or((&all, ""));
        (head.split(' ').nth(1).unwrap().parse().unwrap(), head.to_string(), body.to_string())
    }

    pub fn get(&self, path: &str) -> (u16, String) {
        let (s, _, b) = self.ask("GET", path, &[], "");
        (s, b)
    }

    pub fn rpc(&self, f: &str, args: &str, headers: &[&str]) -> (u16, String) {
        let mut h = vec!["Content-Type: application/json", "X-Lyn-Rpc: 1"];
        h.extend(headers);
        let (s, _, b) = self.ask("POST", "/_lyn/rpc", &h, &format!(r#"{{"fn":"{f}","args":{args}}}"#));
        (s, b)
    }

    /// The result of a server function.
    pub fn call(&self, f: &str, args: &str) -> lyn::Json {
        let (status, body) = self.rpc(f, args, &[]);
        assert_eq!(status, 200, "{f}{args}: {body}");
        lyn::Json::parse(&body).unwrap()["result"].clone()
    }

    /// The page, which has each of these texts.
    pub fn has(&self, path: &str, texts: &[&str]) -> String {
        let (status, body) = self.get(path);
        assert_eq!(status, 200, "{path}: {body}");
        for t in texts {
            assert!(body.contains(t), "{path} doesn't have {t}:\n{body}");
        }
        body
    }
}

