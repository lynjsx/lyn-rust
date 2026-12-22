//! An app of this repository as its users have it: built by `lynrs` and run.
#![allow(dead_code)]

use std::collections::HashMap;
use std::io::{Read, Write};
use std::net::{TcpListener, TcpStream};
use std::path::{Path, PathBuf};
use std::process::{Child, Command, Stdio};
use std::sync::Mutex;
use std::time::{Duration, Instant};

use lyn::compiler::LynConfig;
use lyn::native::run::Builder;

/// The app as a program, built once: a copy of its folder, and the program.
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
    let built = Box::leak(Box::new((dir, exe)));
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

pub fn free_port() -> u16 {
    TcpListener::bind("127.0.0.1:0").unwrap().local_addr().unwrap().port()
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
        let (dir, exe) = program(app);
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
        let port = free_port();
        let mut cmd = Command::new(exe);
        cmd.current_dir(dir).args(["--port", &port.to_string(), "--supervised"]).stdin(Stdio::piped()).stdout(Stdio::null());
        for k in ["LYN_ENV", "APP_ENV", "LYN_ADMIN_PASSWORD", "ADMIN_PASSWORD"] {
            cmd.env_remove(k);
        }
        Self::wait_for(cmd.envs(env.iter().copied()), port) // (None: the port was taken)
    }

    /// Runs a command that serves on a port, and waits until it does.
    pub fn wait_for(cmd: &mut Command, port: u16) -> Option<Self> {
        let mut s = Server { port, child: cmd.spawn().unwrap() };
        let until = Instant::now() + Duration::from_secs(120);
        while Instant::now() < until {
            std::thread::sleep(Duration::from_millis(30));
            if !s.runs() {
                return None;
            }
            if TcpStream::connect(("127.0.0.1", port)).is_ok() {
                return Some(s);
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
        write!(s, "{method} {path} HTTP/1.1\r\n{host}{more}Content-Length: {}\r\nConnection: close\r\n\r\n{body}", body.len()).unwrap();
        let mut all = Vec::new();
        s.read_to_end(&mut all).unwrap();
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

