//! `lynrs serve` and `lynrs build` for an app: writes it as a Cargo package in `.lyn-cache/app`, builds it with the
//! framework, and runs it. A compiler's message about the generated Rust is about the same line of the `.lynrs` file.

use std::collections::BTreeMap;
use std::fs;
use std::io::{self, Write};
use std::path::{Path, PathBuf};
use std::process::{Child, Command, Stdio};
use std::net::TcpListener;
use std::time::{Duration, Instant};

use super::codegen::{translate, App};
use super::settings;
use crate::compiler::Diagnostic;
use crate::compiler::project::{collect_lynrs_files, CompiledProject, LynConfig};
use crate::config::Env;
use crate::crypto::{random_hex, sha256_hex};
use crate::db::{Connection, Migrator};
use crate::json::Json;
use crate::service::{is_worker, SplitPlan};

/// The `.lynrs` files of a project: each with its path from the project's folder.
pub fn sources(dir: &Path, config: &LynConfig) -> Vec<(String, String)> {
    let mut files = Vec::new();
    for s in config.sources.keys() {
        collect_lynrs_files(&dir.join(s), &mut files);
    }
    if files.is_empty() {
        collect_lynrs_files(dir, &mut files);
    }
    files.sort();
    files.dedup();
    files
        .iter()
        .filter_map(|p| {
            let rel = p.strip_prefix(dir).unwrap_or(p).to_string_lossy().replace('\\', "/");
            fs::read_to_string(p).ok().map(|t| (rel, t))
        })
        .collect()
}

pub fn pages_dir(config: &LynConfig) -> String {
    config.pages.clone().unwrap_or_else(|| "ui/pages".into())
}

/// The project a file is in: the nearest folder above it with a lyn.json.
pub fn project_of(file: &Path) -> Option<PathBuf> {
    file.ancestors().skip(1).find(|d| d.join("lyn.json").is_file()).map(Path::to_path_buf)
}

/// What is wrong in one file, read with the rest of its project. `text`: the file as an editor has it.
pub fn check_file(file: &Path, text: &str) -> Vec<Diagnostic> {
    let Some(dir) = project_of(file) else {
        return translate(vec![(file.to_string_lossy().into_owned(), text.to_string())], "").problems;
    };
    let config = match settings::load(&dir) {
        Ok(c) => c,
        Err(d) => return vec![Diagnostic { line: 1, col: 1, message: format!("lyn.json:{}: {}", d.line, d.message), file: file.to_string_lossy().into_owned(), ..d }],
    };
    let rel = file.strip_prefix(&dir).unwrap_or(file).to_string_lossy().replace('\\', "/");
    let mut all = sources(&dir, &config);
    match all.iter_mut().find(|s| s.0 == rel) {
        Some(s) => s.1 = text.to_string(),
        None => all.push((rel.clone(), text.to_string())),
    }
    translate(all, &pages_dir(&config)).problems.into_iter().filter(|p| p.file == rel).collect()
}

/// Whether a host check could not run: Rust or the sources of lyn-rust aren't there. Not about the app.
#[derive(Debug)]
pub struct CannotCheck(pub String);

/// What `rustc` says is wrong in one file of a project, with `cargo check` of the app: the editor's text of the files
/// it has open (`open`, by path) in place of what is on disk. Only when Lyn finds nothing wrong in the project itself,
/// and only errors that are about a line of this file. The package is in the project's cache, in `lsp`, so the checks
/// after the first are quick.
pub fn rust_errors(file: &Path, open: &BTreeMap<PathBuf, String>, limit: Duration) -> Result<Vec<RustError>, CannotCheck> {
    let Some(dir) = project_of(file) else { return Ok(Vec::new()) };
    let Ok(config) = settings::load(&dir) else { return Ok(Vec::new()) };
    let rel = file.strip_prefix(&dir).unwrap_or(file).to_string_lossy().replace('\\', "/");
    let mut all = sources(&dir, &config);
    for (path, text) in &mut all {
        if let Some(t) = open.get(&dir.join(&*path)) {
            *text = t.clone();
        }
    }
    if !all.iter().any(|s| s.0 == rel) {
        match open.get(file) {
            Some(t) => all.push((rel.clone(), t.clone())),
            None => return Ok(Vec::new()),
        }
    }
    let app = translate(all, &pages_dir(&config));
    if !app.problems.is_empty() {
        return Ok(Vec::new());
    }
    let b = Builder::new(&dir, false).map_err(CannotCheck)?;
    let out = b.dir.join(&config.cache).join("lsp");
    b.write_to(&config, &app, &out).map_err(CannotCheck)?;
    match b.cargo("check", &app, &out, Some(limit)) {
        Ok(_) => Ok(Vec::new()),
        // (one error without a place: Cargo itself, not the app)
        Err(e) if e.len() == 1 && e[0].file.is_empty() && e[0].snippet.is_empty() && e[0].code.is_empty() => Err(CannotCheck(e[0].message.clone())),
        Err(e) => Ok(e.into_iter().filter(|e| e.file == rel).collect()),
    }
}

pub fn show(d: &Diagnostic) -> String {
    format!("{}:{}:{}: [{}] {}: {}", d.file, d.line, d.col, d.code, d.severity.as_str(), d.message)
}

/// The lyn-rust checkout apps are built against.
fn root() -> Result<PathBuf, String> {
    let ok = |p: &Path| p.join("src/native/rt.rs").is_file();
    if let Ok(p) = std::env::var("LYN_RUST_ROOT") {
        let p = PathBuf::from(p);
        return if ok(&p) { fs::canonicalize(&p).map_err(|e| e.to_string()) } else { Err(format!("LYN_RUST_ROOT={} isn't a lyn-rust checkout", p.display())) };
    }
    let built = PathBuf::from(env!("CARGO_MANIFEST_DIR"));
    if ok(&built) {
        return Ok(built);
    }
    if let Ok(exe) = std::env::current_exe() {
        if let Some(p) = exe.ancestors().find(|p| ok(p)) {
            return Ok(p.to_path_buf());
        }
    }
    Err("lynrs builds an app with the sources of lyn-rust, and could not find them: set LYN_RUST_ROOT to a checkout".into())
}

/// An error of `rustc`, about a line of a `.lynrs` file (or of the app's setup).
#[derive(Debug, Clone)]
pub struct RustError {
    pub file: String,
    pub line: usize,
    pub code: String,
    pub message: String,
    /// All of it, as the terminal shows it
    pub text: String,
    /// The code it is about, as `rustc` marks it in the generated line
    pub snippet: String,
}

impl RustError {
    pub fn diagnostic(&self) -> Diagnostic {
        Diagnostic {
            file: if self.file.is_empty() { "lyn.json".into() } else { self.file.clone() },
            line: self.line,
            col: 1,
            severity: crate::compiler::DiagnosticSeverity::Error,
            code: if self.code.is_empty() { "rustc".into() } else { self.code.clone() },
            message: self.message.clone(),
            hint: None,
        }
    }
}

pub struct Builder {
    pub dir: PathBuf,
    pub release: bool,
    root: PathBuf,
}

/// Writes a file unless it already says that, so Cargo only builds what changed.
fn write(path: &Path, text: &str) -> Result<(), String> {
    if fs::read_to_string(path).is_ok_and(|t| t == text) {
        return Ok(());
    }
    if let Some(d) = path.parent() {
        fs::create_dir_all(d).map_err(|e| format!("{}: {}", d.display(), e))?;
    }
    fs::write(path, text).map_err(|e| format!("{}: {}", path.display(), e))
}

impl Builder {
    pub fn new(dir: &Path, release: bool) -> Result<Self, String> {
        let dir = fs::canonicalize(dir).map_err(|_| format!("there is no folder {}", dir.display()))?;
        Ok(Self { dir, release, root: root()? })
    }

    pub fn app_dir(&self, config: &LynConfig) -> PathBuf {
        self.dir.join(&config.cache).join("app")
    }

    /// Writes the app's package; what is wrong in its `.lynrs` files as an error.
    pub fn write(&self, config: &LynConfig) -> Result<(App, PathBuf), String> {
        let list = sources(&self.dir, config);
        if list.is_empty() {
            return Err(format!("there are no .lynrs files in {}", self.dir.display()));
        }
        let app = translate(list, &pages_dir(config));
        if !app.problems.is_empty() {
            return Err(app.problems.iter().map(show).collect::<Vec<_>>().join("\n"));
        }
        let out = self.app_dir(config);
        self.write_to(config, &app, &out)?;
        Ok((app, out))
    }

    /// Writes the package of a translated app into the folder `out`.
    fn write_to(&self, config: &LynConfig, app: &App, out: &Path) -> Result<(), String> {
        let (module, setup) = match &config.bootstrap {
            None => (String::new(), "None"),
            Some(b) => {
                let p = self.dir.join(b);
                if !p.is_file() {
                    return Err(format!("lyn.json: \"bootstrap\" names {}, which isn't there", b));
                }
                (format!("#[path = {:?}]\nmod bootstrap;", p.to_string_lossy()), "Some(bootstrap::setup)")
            }
        };
        write(&out.join("src/main.rs"), &app.main.replace("/*BOOTSTRAP*/", &module).replace("setup: SETUP", &format!("setup: {}", setup)))?;
        for (i, text) in app.rust.iter().enumerate() {
            write(&out.join(format!("src/file{}.rs", i)), text)?;
        }
        let features = if cfg!(feature = "sqlite") { "" } else { ", default-features = false" };
        write(
            &out.join("Cargo.toml"),
            &format!(
                "# Written by lynrs\n[package]\nname = \"app\"\nversion = \"0.0.0\"\nedition = \"2024\"\n\n[dependencies]\nlyn-rust = {{ path = {:?}{} }}\n\n[profile.dev]\ndebug = 1\n\n# (passwords are hashed many times over: that takes seconds without)\n[profile.dev.package.lyn-rust]\nopt-level = 1\n\n[workspace]\n",
                self.root.to_string_lossy(), features
            ),
        )?;
        Ok(())
    }

    /// Builds the app: its program, or what is wrong with it.
    pub fn build(&self, config: &LynConfig) -> Result<PathBuf, String> {
        let (app, out) = self.write(config)?;
        let said = self.cargo("build", &app, &out, None).map_err(|e| e.iter().map(|e| e.text.as_str()).collect::<Vec<_>>().join("\n\n"))?;
        // (where it is depends on the target, which the environment or a Cargo config can set)
        let exe = said.lines().filter(|l| l.contains("\"executable\"")).find_map(|l| {
            let j = Json::parse_with_depth(l, 256).ok()?;
            j.get("executable")?.as_str().map(PathBuf::from)
        });
        exe.ok_or_else(|| "Cargo built the app, and didn't say where its program is".to_string())
    }

    /// Has `rustc` check the app, without building it.
    pub fn check(&self, config: &LynConfig) -> Result<(), Vec<RustError>> {
        let one = |text: String| vec![RustError { file: String::new(), line: 1, code: String::new(), message: text.clone(), text, snippet: String::new() }];
        let (app, out) = self.write(config).map_err(one)?;
        self.cargo("check", &app, &out, None).map(|_| ())
    }

    /// Runs Cargo on the app's package: what it said, or the errors. With `limit`, it is stopped after so long.
    fn cargo(&self, what: &str, app: &App, out: &Path, limit: Option<Duration>) -> Result<String, Vec<RustError>> {
        let cargo = std::env::var("CARGO").unwrap_or_else(|_| "cargo".into());
        let one = |text: String| vec![RustError { file: String::new(), line: 1, code: String::new(), message: text.clone(), text, snippet: String::new() }];
        let mut cmd = Command::new(&cargo);
        cmd.current_dir(out).args([what, "--offline", "--quiet", "--message-format=json"]).env("CARGO_TARGET_DIR", out.join("target"));
        if self.release {
            cmd.arg("--release");
        }
        let ran = |e: io::Error| one(format!("could not run {}: {} (lynrs needs Rust: https://rustup.rs)", cargo, e));
        let done = match limit {
            None => cmd.stdin(Stdio::null()).output().map_err(ran)?,
            Some(limit) => {
                let mut child = cmd.stdin(Stdio::null()).stdout(Stdio::piped()).stderr(Stdio::piped()).spawn().map_err(ran)?;
                // (read while it runs: a full pipe would stop it)
                let pipe = |r: Option<Box<dyn io::Read + Send>>| std::thread::spawn(move || {
                    let mut all = Vec::new();
                    if let Some(mut r) = r {
                        let _ = r.read_to_end(&mut all);
                    }
                    all
                });
                let (stdout, stderr) = (pipe(child.stdout.take().map(|r| Box::new(r) as _)), pipe(child.stderr.take().map(|r| Box::new(r) as _)));
                let until = Instant::now() + limit;
                let status = loop {
                    match child.try_wait() {
                        Ok(Some(s)) => break s,
                        Ok(None) if Instant::now() < until => std::thread::sleep(Duration::from_millis(20)),
                        _ => {
                            let _ = child.kill();
                            let _ = child.wait();
                            return Err(one(format!("{} {} took more than {} s", cargo, what, limit.as_secs())));
                        }
                    }
                };
                std::process::Output { status, stdout: stdout.join().unwrap_or_default(), stderr: stderr.join().unwrap_or_default() }
            }
        };
        if done.status.success() {
            return Ok(String::from_utf8_lossy(&done.stdout).into_owned());
        }
        let mut errors: Vec<RustError> = Vec::new();
        for line in String::from_utf8_lossy(&done.stdout).lines() {
            if let Some(e) = self.message(app, line) {
                if !errors.iter().any(|x| x.text == e.text) {
                    errors.push(e);
                }
            }
        }
        if errors.is_empty() {
            errors = one(String::from_utf8_lossy(&done.stderr).trim().to_string());
        }
        Err(errors)
    }

    /// One of Cargo's messages, if it is an error, at its place in the `.lynrs` file.
    fn message(&self, app: &App, line: &str) -> Option<RustError> {
        let j = Json::parse_with_depth(line, 256).ok()?;
        let m = j.get("message")?;
        if m.get("level")?.as_str()? != "error" {
            return None;
        }
        let what = m.get("message")?.as_str()?;
        if what.starts_with("aborting due to") {
            return None;
        }
        let code = m.get("code").and_then(|c| c.get("code")).and_then(Json::as_str).map_or(String::new(), |c| format!("[{}]", c));
        let place = |s: &Json| -> Option<(String, String)> {
            let file = s.get("file_name")?.as_str()?;
            let line = s.get("line_start")?.as_i64()? as usize;
            let n: Option<usize> = file.strip_prefix("src/file").and_then(|f| f.strip_suffix(".rs")).and_then(|f| f.parse().ok());
            let Some(f) = n.and_then(|n| app.files.get(n).map(|f| (n, f))) else {
                let rel = Path::new(file).strip_prefix(&self.dir).map_or(file.to_string(), |p| p.to_string_lossy().into_owned());
                return Some((format!("{}:{}", rel, line), String::new()));
            };
            let own = f.1.source.matches('\n').count() + 1;
            let at = if line <= own { line } else { app.extra_lines[f.0].get(line - own - 1).copied().unwrap_or(own) };
            Some((format!("{}:{}", f.1.path, at), f.1.source.lines().nth(at - 1).unwrap_or("").to_string()))
        };
        let empty = Vec::new();
        let spans = m.get("spans").and_then(Json::as_array).map_or(empty.as_slice(), |s| s);
        let main = spans.iter().find(|s| s.get("is_primary").and_then(Json::as_bool) == Some(true));
        let mut out = String::new();
        // (a message inside a macro of the standard library is about where the app uses it)
        let mut at = main.cloned();
        while let Some(s) = &at {
            let std = s.get("file_name").and_then(Json::as_str).is_some_and(|f| !f.starts_with("src/") && !Path::new(f).starts_with(&self.dir));
            match s.get("expansion").and_then(|e| e.get("span")).filter(|_| std) {
                Some(outer) => at = Some(outer.clone()),
                None => break,
            }
        }
        let mut whole = what.to_string();
        let (mut file, mut line_no) = (String::new(), 1);
        match at.as_ref().and_then(place) {
            Some((p, code_line)) => {
                if let Some((f, n)) = p.rsplit_once(':') {
                    (file, line_no) = (f.to_string(), n.parse().unwrap_or(1));
                }
                out.push_str(&format!("{}: error{}: {}", p, code, what));
                if !code_line.trim().is_empty() {
                    out.push_str(&format!("\n    {}", code_line.trim()));
                }
            }
            None => out.push_str(&format!("error{}: {}", code, what)),
        }
        for s in spans {
            if let Some(l) = s.get("label").and_then(Json::as_str).filter(|l| !l.is_empty()) {
                let primary = s.get("is_primary").and_then(Json::as_bool) == Some(true);
                match place(s).filter(|_| !primary) {
                    Some((p, _)) => out.push_str(&format!("\n  {}: {}", p, l)),
                    None => {
                        out.push_str(&format!("\n  {}", l));
                        // (`cannot find value x in this scope: not found in this scope` says it twice)
                        if l != "not found in this scope" {
                            whole.push_str(&format!(": {}", l));
                        }
                    }
                }
            }
        }
        for c in m.get("children").and_then(Json::as_array).unwrap_or(&[]) {
            if let (Some(l), Some(t)) = (c.get("level").and_then(Json::as_str), c.get("message").and_then(Json::as_str)) {
                if matches!(l, "help" | "note") && !t.starts_with("the following other types") && t.len() < 400 {
                    out.push_str(&format!("\n  {}: {}", l, t));
                }
            }
        }
        // (what the primary span marks in its line)
        let snippet = at.as_ref().and_then(|s| {
            let t = s.get("text")?.as_array()?.first()?;
            let line = t.get("text")?.as_str()?;
            let (a, b) = (t.get("highlight_start")?.as_i64()? as usize, t.get("highlight_end")?.as_i64()? as usize);
            let chars: Vec<char> = line.chars().collect();
            (a >= 1 && a <= b && b <= chars.len() + 1).then(|| chars[a - 1..b - 1].iter().collect::<String>())
        });
        Some(RustError { file, line: line_no, code: code.trim_matches(['[', ']']).to_string(), message: whole, text: out, snippet: snippet.unwrap_or_default() })
    }
}

/// What an app is made from. A change to any of it builds it again.
fn fingerprint(dir: &Path, config: &LynConfig) -> String {
    let mut all = String::new();
    for (p, t) in sources(dir, config) {
        all.push_str(&format!("{}\0{}\0", p, t));
    }
    let mut more = vec!["lyn.json".to_string(), ".env".to_string()];
    // The app's own Rust: the setup and the modules beside it, and the migrations that it runs
    fn rust(dir: &Path, depth: usize, out: &mut Vec<String>) {
        for e in fs::read_dir(dir).into_iter().flatten().flatten() {
            let (p, name) = (e.path(), e.file_name().to_string_lossy().into_owned());
            if name.starts_with('.') || matches!(name.as_str(), "target" | "node_modules" | "dist") {
                continue;
            }
            if p.is_dir() && depth < 4 {
                rust(&p, depth + 1, out);
            } else if name.ends_with(".rs") || name.ends_with(".sql") {
                out.push(p.to_string_lossy().into_owned());
            }
        }
    }
    if let Some(b) = &config.bootstrap {
        let mut found = Vec::new();
        rust(dir.join(b).parent().unwrap_or(dir), 0, &mut found);
        rust(&dir.join(&config.migrations), 0, &mut found);
        found.sort();
        found.dedup();
        more.extend(found);
    }
    for p in more {
        all.push_str(&format!("{}\0{}\0", p, fs::read_to_string(dir.join(&p)).unwrap_or_default()));
    }
    sha256_hex(all.as_bytes())[..16].to_string()
}

/// Ends a process of the app with `lynrs serve`, whatever ends that.
struct Running(Option<Child>);

impl Running {
    fn stop(&mut self) {
        if let Some(mut c) = self.0.take() {
            let _ = c.kill();
            let _ = c.wait();
        }
    }
}

impl Drop for Running {
    fn drop(&mut self) {
        self.stop();
    }
}

pub struct ServeOptions {
    pub host: String,
    pub port: Option<String>,
    pub hot: bool,
    /// Each `#[service]` as processes of its own: so many of each
    pub split: Option<usize>,
}

/// A process of a service, as `lynrs serve --split` started it.
struct Worker {
    service: String,
    port: u16,
    process: Running,
    /// When it started last, and how often it ended soon after
    since: Instant,
    failures: u32,
}

/// What `lynrs serve --split` tells its processes: the environment, so that the key isn't in the list of processes.
struct SplitRun {
    key: String,
    plan: SplitPlan,
    /// How to start a worker again
    exe: PathBuf,
    dir: PathBuf,
    build: String,
    workers: Vec<Worker>,
}

impl SplitRun {
    fn new(services: &[String], gateway: u16, replicas: usize, env: &Env, dir: &Path, exe: &Path, build: &str) -> Result<Self, String> {
        let key = match env.get("INTERNAL_SERVICE_KEY").filter(|k| !k.is_empty()) {
            Some(k) => k,
            None => random_hex(32).map_err(|e| e.to_string())?,
        };
        let plan = SplitPlan::build(services, gateway, replicas)?;
        Ok(Self { key, plan, exe: exe.into(), dir: dir.into(), build: build.into(), workers: Vec::new() })
    }

    /// Starts every worker, and waits until it answers: one after the other, as each may have tables to make.
    fn start(&mut self, out: &mut dyn Write) -> Result<(), String> {
        for (service, ports) in self.plan.services.clone() {
            for port in ports {
                // (who has the port now would get the calls)
                if TcpListener::bind(("127.0.0.1", port)).is_err() {
                    return Err(format!("port {} is taken: the processes of --split use the ports after the app's", port));
                }
                let mut process = self.spawn(&service, port)?;
                let until = Instant::now() + Duration::from_secs(60);
                // (not just any program that has come to listen there)
                while !matches!(is_worker(&format!("http://127.0.0.1:{}", port), &service, &self.key), Ok(true)) {
                    if process.0.as_mut().is_none_or(|c| !matches!(c.try_wait(), Ok(None))) {
                        return Err(format!("service {} ended while it started", service));
                    }
                    if Instant::now() > until {
                        return Err(format!("service {} doesn't answer on port {}", service, port));
                    }
                    std::thread::sleep(Duration::from_millis(30));
                }
                self.workers.push(Worker { service: service.clone(), port, process, since: Instant::now(), failures: 0 });
            }
        }
        let _ = writeln!(out, "[lynrs] split: {}", self.plan.split_env);
        Ok(())
    }

    fn spawn(&self, service: &str, port: u16) -> Result<Running, String> {
        let mut cmd = Command::new(&self.exe);
        cmd.current_dir(&self.dir).args(["--supervised", "--host", "127.0.0.1", "--port", &port.to_string(), "--build", &self.build]);
        cmd.env("LYN_SERVICE", service).env("LYN_SPLIT_SERVICES", "").env("INTERNAL_SERVICE_KEY", &self.key);
        Ok(Running(Some(cmd.stdin(Stdio::piped()).spawn().map_err(|e| format!("could not start {}: {}", self.exe.display(), e))?)))
    }

    /// Starts the workers again that ended.
    fn look(&mut self, out: &mut dyn Write) {
        for i in 0..self.workers.len() {
            let w = &mut self.workers[i];
            let Some(Ok(Some(code))) = w.process.0.as_mut().map(Child::try_wait) else {
                // (after it ended: a little later each time)
                if w.process.0.is_some() || w.since.elapsed() < Duration::from_secs(1 << w.failures.min(5)) {
                    continue;
                }
                let (service, port) = (w.service.clone(), w.port);
                let again = self.spawn(&service, port);
                let w = &mut self.workers[i];
                w.since = Instant::now();
                match again {
                    Ok(p) => w.process = p,
                    Err(e) => {
                        let _ = writeln!(out, "[lynrs] {}", e);
                    }
                }
                continue;
            };
            w.failures = if w.since.elapsed() > Duration::from_secs(60) { 0 } else { w.failures + 1 };
            w.since = Instant::now();
            w.process = Running(None);
            let _ = writeln!(out, "[lynrs] service {} on port {} ended ({}): it is started again", w.service, w.port, code);
            let _ = out.flush();
        }
    }
}

/// Builds the app and runs it. In development it is built again when a file changes, unless `hot` is off; while a change
/// doesn't build, the app that runs shows what is wrong on its pages.
pub fn serve(dir: &Path, opts: &ServeOptions, out: &mut dyn Write) -> Result<u8, String> {
    let env = Env::load_file(dir.join(".env"));
    let production = env.is_production();
    if production {
        Env::check_secret(&env.get("APP_SECRET").unwrap_or_default(), true)?;
    }
    let builder = Builder::new(dir, production)?;
    let hot = opts.hot && !production;
    let mut app = Running(None);
    let mut parts: Option<SplitRun> = None;
    let mut last = String::new();
    let mut first = true;
    // (while lyn.json can't be read, the app that runs goes on with the one it has)
    let mut config = LynConfig::default();
    loop {
        let read = settings::load_or_say(&builder.dir);
        if let Ok(c) = &read {
            config = c.clone();
        }
        let now = if hot || first { fingerprint(&builder.dir, &config) } else { last.clone() };
        if now != last {
            let status = builder.app_dir(&config).join("status/build.txt");
            let _ = writeln!(out, "[lynrs] building {}{}", dir.display(), if first { " (the first build compiles lyn-rust too)" } else { "" });
            let _ = out.flush();
            first = false;
            match read.and_then(|c| builder.build(&c)) {
                Ok(exe) => {
                    app.stop();
                    parts = None;
                    write(&status, &format!("ok {}\n", now))?;
                    // (a copy: the next build replaces the program while this one runs)
                    let run = exe.with_file_name(format!("app-running{}", std::env::consts::EXE_SUFFIX));
                    let _ = fs::remove_file(&run);
                    fs::copy(&exe, &run).map_err(|e| format!("{}: {}", run.display(), e))?;
                    let mut cmd = Command::new(&run);
                    cmd.current_dir(&builder.dir).args(["--supervised", "--host", &opts.host, "--build", &now, "--status"]).arg(&status);
                    if let Some(p) = &opts.port {
                        cmd.args(["--port", p]);
                    }
                    if hot {
                        cmd.arg("--hot");
                    }
                    if let Some(replicas) = opts.split {
                        let services = CompiledProject::scan_and_compile(&builder.dir).services;
                        if services.is_empty() {
                            let _ = writeln!(out, "[lynrs] --split: no function has #[service(\"...\")], so this is one process");
                        } else {
                            let port = opts.port.clone().or_else(|| env.get("APP_PORT")).unwrap_or_else(|| "8080".into());
                            let port = port.parse().map_err(|_| "--port needs a number")?;
                            let mut s = SplitRun::new(&services, port, replicas, &env, &builder.dir, &run, &now)?;
                            s.start(out)?;
                            cmd.env("LYN_SERVICE", "").env("LYN_SPLIT_SERVICES", &s.plan.split_env).env("INTERNAL_SERVICE_KEY", &s.key);
                            parts = Some(s);
                        }
                    }
                    app.0 = Some(cmd.stdin(Stdio::piped()).spawn().map_err(|e| format!("could not start {}: {}", run.display(), e))?);
                }
                Err(e) => {
                    write(&status, &format!("error\n{}", e))?;
                    let _ = writeln!(out, "{}", e);
                    if !hot {
                        return Ok(1);
                    }
                    let _ = writeln!(out, "[lynrs] {}", if app.0.is_some() { "not rebuilt: the app's pages show this until it is fixed" } else { "nothing to serve until this is fixed" });
                }
            }
            let _ = out.flush();
            last = now;
        }
        if let Some(s) = &mut parts {
            s.look(out);
        }
        if let Some(c) = &mut app.0 {
            if let Ok(Some(code)) = c.try_wait() {
                app.0 = None;
                let _ = writeln!(out, "[lynrs] the app ended ({})", code);
                if !hot || !code.success() {
                    return Ok(code.code().unwrap_or(1).clamp(0, 255) as u8);
                }
            }
        }
        std::thread::sleep(Duration::from_millis(300));
    }
}

/// `lynrs build`: one optimized program.
pub fn build(dir: &Path, to: &Path, out: &mut dyn Write) -> Result<u8, String> {
    let builder = Builder::new(dir, true)?;
    let config = settings::load_or_say(&builder.dir)?;
    let _ = writeln!(out, "[lynrs] building {} (optimized: this takes a while)", dir.display());
    let _ = out.flush();
    let exe = match builder.build(&config) {
        Ok(e) => e,
        Err(e) => {
            let _ = writeln!(out, "{}", e);
            return Ok(1);
        }
    };
    let to = if to.is_absolute() { to.to_path_buf() } else { builder.dir.join(to) };
    fs::create_dir_all(&to).map_err(|e| format!("{}: {}", to.display(), e))?;
    let target = to.join(format!("app{}", std::env::consts::EXE_SUFFIX));
    let _ = fs::remove_file(&target);
    fs::copy(&exe, &target).map_err(|e| format!("{}: {}", target.display(), e))?;
    let _ = writeln!(out, "Built {}. Run it in the project's folder: it reads .env and serves {}/", target.display(), config.public);
    Ok(0)
}

/// `lynrs queue:work` and the like: the app does them, as its jobs and tasks are its own code.
pub fn command(dir: &Path, args: &[String], out: &mut dyn Write) -> Result<u8, String> {
    let env = Env::load_file(dir.join(".env"));
    let builder = Builder::new(dir, env.is_production())?;
    let config = settings::load_or_say(&builder.dir)?;
    let exe = match builder.build(&config) {
        Ok(e) => e,
        Err(e) => {
            let _ = writeln!(out, "{}", e);
            return Ok(1);
        }
    };
    let failed = |e: std::io::Error| format!("{}: {}", exe.display(), e);
    let mut app = Command::new(&exe).current_dir(&builder.dir).args(args).stdout(Stdio::piped()).spawn().map_err(failed)?;
    // (what it says comes as it is said: some of these go on for long)
    if let Some(mut said) = app.stdout.take() {
        let mut buf = [0u8; 4096];
        while let Ok(n @ 1..) = std::io::Read::read(&mut said, &mut buf) {
            let _ = out.write_all(&buf[..n]);
            let _ = out.flush();
        }
    }
    Ok(app.wait().map_err(failed)?.code().unwrap_or(1).clamp(0, 255) as u8)
}

/// `lynrs migrate`, `migrate:status` and `migrate:rollback`.
pub fn migrate(dir: &Path, what: &str, out: &mut dyn Write) -> Result<u8, String> {
    let dir = fs::canonicalize(dir).map_err(|_| format!("there is no folder {}", dir.display()))?;
    let config = settings::load_or_say(&dir)?;
    let folder = dir.join(&config.migrations);
    let m = Migrator::from_dir(&folder)?;
    if m.is_empty() {
        let _ = writeln!(out, "There are no .sql files in {} (lynrs make:migration writes one)", folder.display());
        return Ok(0);
    }
    let env = Env::load_file(dir.join(".env"));
    let path = super::rt::serve::database_path(&dir, &env);
    if what == "migrate:status" && !path.is_file() {
        let _ = writeln!(out, "{} doesn't exist yet: nothing has run", path.display());
        return Ok(0);
    }
    let db = Connection::open_sqlite(&path.to_string_lossy(), true)?;
    match what {
        "migrate:status" => {
            for (name, ran, batch) in m.status(&db)? {
                let _ = writeln!(out, "{}  {}", if ran { format!("ran (batch {})", batch) } else { "pending".into() }, name);
            }
        }
        "migrate:rollback" => {
            let done = m.rollback(&db)?;
            for n in &done {
                let _ = writeln!(out, "Rolled back {}", n);
            }
            if done.is_empty() {
                let _ = writeln!(out, "There is nothing to roll back");
            }
        }
        _ => {
            let done = m.migrate(&db)?;
            for n in &done {
                let _ = writeln!(out, "Ran {}", n);
            }
            if done.is_empty() {
                let _ = writeln!(out, "Nothing to run: {} is up to date", path.display());
            }
        }
    }
    Ok(0)
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Cargo's messages that aren't about a line of a page: not errors, without a place, in the setup file, in a
    /// macro of the standard library.
    #[test]
    fn cargo_messages_without_a_place_in_a_page() {
        let dir = fs::canonicalize(std::env::temp_dir()).unwrap();
        let b = Builder::new(&dir, false).unwrap();
        let app = translate(vec![("ui/pages/index.lynrs".into(), "pub fn Index() -> Node {\n    return (<p>hi</p>);\n}\n".into())], "ui/pages");
        let msg = |m: &str| b.message(&app, &format!(r#"{{"reason":"compiler-message","message":{}}}"#, m));
        assert!(msg(r#"{"level":"warning","message":"unused"}"#).is_none());
        assert!(msg(r#"{"level":"error","message":"aborting due to 1 previous error"}"#).is_none());
        let e = msg(r#"{"level":"error","message":"linking failed","spans":[]}"#).unwrap();
        assert_eq!((e.file.as_str(), e.line, e.text.as_str(), e.snippet.as_str()), ("", 1, "error: linking failed", ""));
        let setup = format!(r#"{{"level":"error","message":"m","code":{{"code":"E0425"}},"spans":[{{"file_name":"{}","line_start":4,"is_primary":true,"label":"here"}}]}}"#, dir.join("setup.rs").display());
        let e = msg(&setup).unwrap();
        assert_eq!((e.file.as_str(), e.line, e.code.as_str()), ("setup.rs", 4, "E0425"));
        let e = msg(r#"{"level":"error","message":"m","spans":[{"file_name":"/rustlib/src/fmt.rs","line_start":9,"is_primary":true,"expansion":{"span":{"file_name":"src/file0.rs","line_start":2,"is_primary":true}}}]}"#).unwrap();
        assert_eq!((e.file.as_str(), e.line), ("ui/pages/index.lynrs", 2));
    }

    /// A file that isn't one of the project's sources is read with them.
    #[test]
    fn a_file_outside_the_sources_is_checked_with_them() {
        let dir = fs::canonicalize(std::env::temp_dir()).unwrap().join(format!("lyn check outside {}", crate::crypto::random_hex(6).unwrap()));
        fs::create_dir_all(dir.join("ui/pages")).unwrap();
        fs::write(dir.join("lyn.json"), "{}").unwrap();
        fs::write(dir.join("ui/pages/index.lynrs"), "pub fn Index() -> Node {\n    return (<p>hi</p>);\n}\n").unwrap();
        let found = check_file(&dir.join("notes.lynrs"), "pub fn Bad() -> Node {\n    return (<div html={x}><span>bad</span></div>);\n}\n");
        assert_eq!(found.iter().map(|d| d.code.as_str()).collect::<Vec<_>>(), ["LYNRS002"]);
        fs::remove_dir_all(&dir).unwrap();
    }
}
