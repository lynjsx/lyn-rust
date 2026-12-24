//! `lynrs serve` and `lynrs build` for an app: writes it as a Cargo package in `.lyn-cache/app`, builds it with the
//! framework, and runs it. A compiler's message about the generated Rust is about the same line of the `.lynrs` file.

use std::cell::Cell;
use std::collections::BTreeMap;
use std::ffi::OsStr;
use std::fs;
use std::io::{self, Read, Write};
use std::path::{Path, PathBuf};
use std::process::{Child, Command, Output, Stdio};
use std::net::TcpListener;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{mpsc, Arc, Mutex};
use std::time::{Duration, Instant};

use super::codegen::{translate, App};
use super::place::number_of;
use super::settings;
use crate::compiler::{cache_folder, Diagnostic};
use crate::compiler::project::{collect_sources, CompiledProject, LynConfig};
use crate::config::Env;
use crate::crypto::{random_hex, sha256_hex};
use crate::db::Migrator;
use crate::dev::confine::{self, memory_of, Confine};
use crate::json::Json;
use crate::service::{is_worker, SplitPlan};
use crate::sync::Held;

/// The source files of a project (`.lynrs` and `.lrs`): each with its path from the project's folder.
pub fn sources(dir: &Path, config: &LynConfig) -> Vec<(String, String)> {
    let mut files = Vec::new();
    for s in config.sources.keys() {
        collect_sources(&dir.join(s), &mut files);
    }
    if files.is_empty() {
        collect_sources(dir, &mut files);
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
    /// The name of its program
    package: &'static str,
    /// Where Cargo builds it, if not in the app's own folder
    target: Option<PathBuf>,
    /// For code that isn't the project's own: it gets nothing of this process's environment, and keeps to these limits
    alone: Option<Limits>,
    /// How many `.lynrs` files were other than at the last build
    changed: Cell<usize>,
}

/// What Cargo and `rustc` need of the environment.
const TOOLS: [&str; 14] = ["PATH", "HOME", "USERPROFILE", "SYSTEMROOT", "TMPDIR", "TEMP", "TMP", "CARGO", "CARGO_HOME", "RUSTUP_HOME", "RUSTUP_TOOLCHAIN", "LYN_RUST_ROOT", "SDKROOT", "DEVELOPER_DIR"];

/// Writes a file unless it already says that, so Cargo only builds what changed: whether it did.
fn write(path: &Path, text: &str) -> Result<bool, String> {
    if fs::read_to_string(path).is_ok_and(|t| t == text) {
        return Ok(false);
    }
    if let Some(d) = path.parent() {
        fs::create_dir_all(d).map_err(|e| format!("{}: {}", d.display(), e))?;
    }
    fs::write(path, text).map(|_| true).map_err(|e| format!("{}: {}", path.display(), e))
}

/// How much a program that isn't the project's own may take.
#[derive(Clone, Copy)]
pub(crate) struct Limits {
    pub time: Duration,
    /// Of what it says
    pub bytes: u64,
    /// Of memory, where the system tells it
    pub memory: u64,
}

/// What a program says, if it keeps to its limits. What it started ends with it.
fn output(cmd: &mut Command, limits: Limits) -> Result<Output, String> {
    cmd.stdin(Stdio::null()).stdout(Stdio::piped()).stderr(Stdio::piped());
    #[cfg(unix)]
    std::os::unix::process::CommandExt::process_group(cmd, 0);
    let mut child = cmd.spawn().map_err(|e| e.to_string())?;
    let size = Arc::new(AtomicU64::new(0));
    let read = |pipe: Option<Box<dyn Read + Send>>| {
        let (size, all, (done, ended)) = (size.clone(), Arc::new(Mutex::new(Vec::new())), mpsc::channel::<()>());
        let into = all.clone();
        std::thread::spawn(move || {
            let (_done, mut pipe, mut some) = (done, pipe?, [0u8; 16 * 1024]);
            // (what comes after too much isn't kept, nor read: the program waits until it is ended)
            while let Ok(n) = pipe.read(&mut some) {
                into.lock().held().extend_from_slice(&some[..n]);
                if n == 0 || size.fetch_add(n as u64, Ordering::SeqCst) + n as u64 > limits.bytes {
                    break;
                }
            }
            Some(())
        });
        (all, ended)
    };
    let (said, errors) = (read(child.stdout.take().map(|p| Box::new(p) as _)), read(child.stderr.take().map(|p| Box::new(p) as _)));
    let until = Instant::now() + limits.time;
    let status = loop {
        let ended = child.try_wait().map_err(|e| e.to_string())?;
        let over = if size.load(Ordering::SeqCst) > limits.bytes {
            Some(format!("it said more than {} bytes", limits.bytes))
        } else if ended.is_some() {
            None
        } else if Instant::now() > until {
            Some(format!("it took more than {} seconds", limits.time.as_secs_f64()))
        } else {
            (memory_of(child.id()) > limits.memory).then(|| format!("it took more than {} MB of memory", limits.memory >> 20))
        };
        if ended.is_some() || over.is_some() {
            #[cfg(unix)]
            {
                unsafe extern "C" {
                    fn kill(pid: i32, signal: i32) -> i32;
                }
                // SAFETY: only the group is meant that this program was given above; 9 is SIGKILL
                unsafe { kill(-(child.id() as i32), 9) };
            }
            let _ = child.kill();
            let _ = child.wait();
        }
        match (over, ended) {
            (Some(why), _) => return Err(why),
            (None, Some(s)) => break s,
            _ => std::thread::sleep(Duration::from_millis(10)),
        }
    };
    // (who left its group could hold them open for ever, and isn't waited for)
    let all = |(all, ended): (Arc<Mutex<Vec<u8>>>, mpsc::Receiver<()>)| {
        let _ = ended.recv_timeout(Duration::from_secs(1));
        std::mem::take(&mut *all.lock().held())
    };
    let (stdout, stderr) = (all(said), all(errors));
    if size.load(Ordering::SeqCst) > limits.bytes {
        return Err(format!("it said more than {} bytes", limits.bytes));
    }
    Ok(Output { status, stdout, stderr })
}

impl Builder {
    pub fn new(dir: &Path, release: bool) -> Result<Self, String> {
        let dir = fs::canonicalize(dir).map_err(|_| format!("there is no folder {}", dir.display()))?;
        Ok(Self { dir, release, root: root()?, package: "app", target: None, alone: None, changed: Cell::new(0) })
    }

    pub(crate) fn package(mut self, name: &'static str) -> Self {
        self.package = name;
        self
    }

    pub(crate) fn target(mut self, dir: PathBuf) -> Self {
        self.target = Some(dir);
        self
    }

    pub(crate) fn alone(mut self, limits: Limits) -> Self {
        self.alone = Some(limits);
        self
    }

    /// Runs the program in the project's folder, with nothing of this process's environment, to draw a page and do nothing
    /// else: what it says.
    pub(crate) fn run(&self, exe: &Path, args: &[&str], limits: Limits) -> Result<String, String> {
        let args: Vec<&OsStr> = args.iter().map(OsStr::new).collect();
        let mut cmd = Confine { read: vec![self.dir.clone()], write: Vec::new(), draws: true }.command(exe, &args)?;
        cmd.current_dir(&self.dir).env_clear().envs([("HOME", &self.dir), ("TMPDIR", &self.dir)]);
        let done = output(&mut cmd, limits)?;
        if !done.status.success() {
            let why: String = String::from_utf8_lossy(&done.stderr).trim().chars().take(2000).collect();
            return Err(if why.is_empty() { format!("its process ended with {}", done.status) } else { why });
        }
        String::from_utf8(done.stdout).map_err(|e| e.to_string())
    }

    pub fn app_dir(&self, config: &LynConfig) -> PathBuf {
        self.dir.join(&config.cache).join("app")
    }

    /// Writes the app's package; what is wrong in its `.lynrs` files as an error.
    pub fn write(&self, config: &LynConfig) -> Result<(App, PathBuf), String> {
        let list = sources(&self.dir, config);
        if list.is_empty() {
            return Err(format!("there are no .lynrs or .lrs files in {}", self.dir.display()));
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
        // (first the file that says whose folder it is)
        cache_folder::may_write(out)?;
        let features = if cfg!(feature = "sqlite") { "" } else { ", default-features = false" };
        write(
            &out.join("Cargo.toml"),
            &format!(
                "{}[package]\nname = {:?}\nversion = \"0.0.0\"\nedition = \"2024\"\n\n[dependencies]\nlyn-rust = {{ path = {:?}{} }}\n\n[profile.dev]\ndebug = 1\n\n# (passwords are hashed many times over: that takes seconds without)\n[profile.dev.package.lyn-rust]\nopt-level = 1\n\n[workspace]\n",
                cache_folder::WRITTEN, self.package, self.root.to_string_lossy(), features
            ),
        )?;
        write(&out.join("src/main.rs"), &app.main.replace("/*BOOTSTRAP*/", &module).replace("setup: SETUP", &format!("setup: {}", setup)))?;
        let mut changed = 0;
        for (i, text) in app.rust.iter().enumerate() {
            changed += usize::from(write(&out.join(format!("src/file{}.rs", i)), text)?);
        }
        self.changed.set(changed);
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
        let target = self.target.clone().unwrap_or_else(|| out.join("target"));
        let mut args: Vec<&OsStr> = [what, "--offline", "--quiet", "--message-format=json"].map(OsStr::new).into();
        // (not in the environment, which `env!` in the code could read)
        args.extend([OsStr::new("--target-dir"), target.as_os_str()]);
        if self.release {
            args.push(OsStr::new("--release"));
        }
        let mut cmd = match self.alone {
            None => {
                let mut c = Command::new(&cargo);
                c.args(&args);
                c
            }
            // Somebody else's code: no `include!` of it reads what isn't Rust's or Lyn's, whatever was missed before
            Some(_) => {
                let _ = fs::create_dir_all(&target);
                let mut read = confine::tools();
                read.push(self.root.clone());
                let mut c = Confine { read, write: vec![self.dir.clone(), target.clone()], draws: false }.command(&program(&cargo), &args).map_err(one)?;
                c.env_clear().envs(TOOLS.iter().filter_map(|k| Some((*k, std::env::var_os(k)?)))).env("TMPDIR", &self.dir);
                c
            }
        };
        cmd.current_dir(out);
        let ran = |e: String| one(format!("could not run {}: {} (lynrs needs Rust: https://rustup.rs)", cargo, e));
        let done = match (self.alone, limit) {
            (Some(limits), _) => output(&mut cmd, limits).map_err(ran)?,
            (None, None) => cmd.stdin(Stdio::null()).output().map_err(|e| ran(e.to_string()))?,
            (None, Some(limit)) => {
                let mut child = cmd.stdin(Stdio::null()).stdout(Stdio::piped()).stderr(Stdio::piped()).spawn().map_err(|e| ran(e.to_string()))?;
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
            let number = |k: &str| s.get(k)?.as_i64()?.try_into().ok();
            let line: u32 = number("line_start")?;
            let Some((f, lines)) = number_of(file).and_then(|n| Some((app.files.get(n)?, app.lines.get(n)?))) else {
                let rel = Path::new(file).strip_prefix(&self.dir).map_or(file.to_string(), |p| p.to_string_lossy().into_owned());
                return Some((format!("{}:{}", rel, line), String::new()));
            };
            let at = lines.in_file(line, number("column_start").unwrap_or(1));
            Some((format!("{}:{}", f.path, at), f.source.lines().nth(at - 1).unwrap_or("").to_string()))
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
                    // (`a local variable with a similar name exists`: which one)
                    let better = c.get("spans").and_then(Json::as_array).filter(|s| s.len() == 1).and_then(|s| s[0].get("suggested_replacement")?.as_str());
                    let better = better.map(str::trim).filter(|b| !b.is_empty() && b.len() < 80 && !b.contains('\n') && !t.contains(&format!("`{}`", b)));
                    out.push_str(&format!("\n  {}: {}{}", l, t, better.map_or(String::new(), |b| format!(": {}", b))));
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

/// Where a program is that `PATH` knows.
fn program(name: &str) -> PathBuf {
    let path = std::env::var_os("PATH").unwrap_or_default();
    let found = if name.contains(['/', '\\']) { None } else { std::env::split_paths(&path).map(|d| d.join(name)).find(|p| p.is_file()) };
    found.unwrap_or_else(|| PathBuf::from(name))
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

/// The copy of an app's program that one `lynrs serve` runs: another one of the same project has its own.
struct Copied(PathBuf);

impl Copied {
    /// Its name has the number of this process, so that what a killed `lynrs` left can be told from what still runs.
    fn new(exe: &Path) -> Self {
        static COPIES: std::sync::atomic::AtomicUsize = std::sync::atomic::AtomicUsize::new(0);
        for e in exe.parent().and_then(|d| fs::read_dir(d).ok()).into_iter().flatten().flatten() {
            let name = e.file_name().to_string_lossy().into_owned();
            let left = name.strip_prefix("app-running").map(|n| n.split(['-', '.']).find_map(|p| p.parse::<u32>().ok()));
            // (one without a number is an older lynrs's)
            if left.is_some_and(|id| id.is_none_or(|id| id != std::process::id() && !is_running(id))) {
                let _ = fs::remove_file(e.path());
            }
        }
        let n = COPIES.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
        Self(exe.with_file_name(format!("app-running-{}-{}{}", std::process::id(), n, std::env::consts::EXE_SUFFIX)))
    }

    /// (a copy: the next build replaces the program while this one runs)
    fn take(&self, exe: &Path) -> Result<(), String> {
        let _ = fs::remove_file(&self.0);
        fs::copy(exe, &self.0).map(drop).map_err(|e| format!("{}: {}", self.0.display(), e))
    }
}

impl Drop for Copied {
    fn drop(&mut self) {
        let _ = fs::remove_file(&self.0);
    }
}

/// Whether there is a process with this number. Where nobody can say, a program that runs can't be removed anyway.
fn is_running(id: u32) -> bool {
    #[cfg(unix)]
    {
        unsafe extern "C" {
            fn kill(pid: i32, signal: i32) -> i32;
        }
        // (somebody else's process may not be asked: then it is there)
        i32::try_from(id).is_ok_and(|id| id > 0 && (unsafe { kill(id, 0) } == 0 || std::io::Error::last_os_error().raw_os_error() == Some(1)))
    }
    #[cfg(not(unix))]
    {
        let _ = id;
        false
    }
}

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
    let env = Env::load_file(dir.join(".env")).readable()?;
    let production = env.is_production();
    // (first what makes it production, when that is a surprise)
    settings::say_notices(&LynConfig::load(dir), &env);
    if production {
        Env::check_secret(&env.app_key().unwrap_or_default(), true).map_err(|e| format!("APP_KEY: {}", e))?;
    }
    let builder = Builder::new(dir, production)?;
    let hot = opts.hot && !production;
    let port_of = |config: &LynConfig| opts.port.clone().or_else(|| env.get("APP_PORT")).unwrap_or_else(|| config.port.unwrap_or(8080).to_string());
    // (said before the build, which takes a while)
    if let Some(port) = settings::load(&builder.dir).ok().and_then(|c| port_of(&c).parse::<u16>().ok()) {
        if std::net::TcpListener::bind((opts.host.as_str(), port)).is_err_and(|e| e.kind() == std::io::ErrorKind::AddrInUse) {
            return Err(format!("port {} is already in use on {}, perhaps by another `lynrs serve`: stop that program, or choose another port with --port", port, opts.host));
        }
    }
    // (dropped last, when nothing runs any more)
    let mut copied: Option<Copied> = None;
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
            settings::say_notices(c, &env);
        }
        let now = if hot || first { fingerprint(&builder.dir, &config) } else { last.clone() };
        if now != last {
            let status = builder.app_dir(&config).join("status/build.txt");
            let _ = writeln!(out, "[lynrs] building {}{}", dir.display(), if first { " (the first build compiles lyn-rust too)" } else { "" });
            let _ = out.flush();
            first = false;
            let start = Instant::now();
            match read.and_then(|c| builder.build(&c)) {
                Ok(exe) => {
                    if !production {
                        // For Studio's Overview
                        let took = crate::dev::studio::compile_json(start.elapsed().as_secs_f64() * 1000.0, builder.changed.get(), sources(&builder.dir, &config).len());
                        write(&crate::dev::studio::compile_file(&builder.dir, &config), &took.to_json_string())?;
                    }
                    app.stop();
                    parts = None;
                    write(&status, &format!("ok {}\n", now))?;
                    let copy = copied.get_or_insert_with(|| Copied::new(&exe));
                    copy.take(&exe)?;
                    let run = copy.0.clone();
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
                            let port = port_of(&config).parse().map_err(|_| "--port needs a number")?;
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
    settings::say_notices(&config, &Env::load_file(builder.dir.join(".env")));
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
    let _ = writeln!(out, "Built {}. Run it in the project's folder: it reads .env and serves {}/. It runs as in production unless LYN_ENV or APP_ENV says something else", target.display(), config.public);
    Ok(0)
}

/// `lynrs queue:work` and the like: the app does them, as its jobs and tasks are its own code.
pub fn command(dir: &Path, args: &[String], out: &mut dyn Write) -> Result<u8, String> {
    let env = Env::load_file(dir.join(".env")).readable()?;
    let builder = Builder::new(dir, env.is_production())?;
    let config = settings::load_or_say(&builder.dir)?;
    settings::say_notices(&config, &env);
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
    let env = Env::load_file(dir.join(".env")).readable()?;
    settings::say_notices(&config, &env);
    let folder = dir.join(&config.migrations);
    let m = Migrator::from_dir(&folder)?;
    if m.is_empty() {
        let _ = writeln!(out, "There are no .sql files in {} (lynrs make:migration writes one)", folder.display());
        return Ok(0);
    }
    let path = super::rt::serve::database_path(&dir, &env)?;
    if what == "migrate:status" && !path.is_file() {
        let _ = writeln!(out, "{} doesn't exist yet: nothing has run", path.display());
        return Ok(0);
    }
    let db = super::rt::serve::open_database(&path)?;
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
    use crate::temp::Temp;

    /// What isn't the project's own gets so much time and no more.
    #[cfg(unix)]
    #[test]
    fn a_program_that_doesnt_end() {
        let dir = Temp::new("lyn run é");
        let limits = |time: u64, bytes: u64| Limits { time: Duration::from_millis(time), bytes, memory: 1 << 40 };
        let ran = |script: &str, time: u64, bytes: u64| output(Command::new("sh").args(["-c", script]).current_dir(&dir), limits(time, bytes));
        // Whoever a program started is gone with it: this one would say so later
        let left = |why: &str| {
            std::thread::sleep(Duration::from_millis(900));
            assert!(!dir.join("late").exists(), "{why}");
        };
        let start = Instant::now();
        assert_eq!(ran("(sleep 0.8; echo x > late) & sleep 30", 200, 100).unwrap_err(), "it took more than 0.2 seconds");
        left("after its time");
        assert!(ran("(sleep 0.8; echo x > late) & echo started", 20_000, 100).unwrap().status.success());
        left("when it ended itself");
        assert_eq!(ran("(sleep 0.8; echo x > late) & while true; do echo 0123456789; done", 20_000, 5_000).unwrap_err(), "it said more than 5000 bytes");
        left("after it said too much");
        assert!(start.elapsed() < Duration::from_secs(15));
        // One that got away, into a group of its own, isn't waited for
        let start = Instant::now();
        assert_eq!(ran("set -m; sleep 20 & echo done", 20_000, 100).unwrap().stdout, b"done\n");
        assert_eq!(ran("set -m; sleep 20 & set +m; sleep 30", 200, 100).unwrap_err(), "it took more than 0.2 seconds");
        assert!(start.elapsed() < Duration::from_secs(15));
        assert!(ran("echo 0123456789 >&2", 20_000, 5).unwrap_err().contains("more than 5 bytes"), "too much, and over already");
        let o = ran("i=0; while [ $i -lt 9000 ]; do echo 0123456789; i=$((i+1)); done; echo no >&2; exit 3", 20_000, 100_000).unwrap();
        assert_eq!((o.status.code(), o.stdout.len(), o.stderr.as_slice()), (Some(3), 99_000, &b"no\n"[..]));
        assert!(output(&mut Command::new("/no/such/program"), limits(1000, 10)).is_err());

        fs::remove_dir_all(&dir).unwrap();
        assert!(Builder::new(&dir, false).err().unwrap().contains("there is no folder"));
    }

    /// Cargo's messages that aren't about a line of a page: not errors, without a place, in the setup file, in a
    /// macro of the standard library.
    /// Each `lynrs serve` has a copy of the program of its own; what one left that was killed goes with the next.
    #[test]
    #[cfg(unix)]
    fn copies_of_the_program() {
        let dir = crate::temp::Temp::new("copies of the program");
        let exe = dir.join("app");
        fs::write(&exe, "program").unwrap();
        let mut gone = Command::new("true").spawn().unwrap();
        gone.wait().unwrap();
        for old in ["app-running".to_string(), format!("app-running-{}-0", gone.id()), "app-running-1-0".into(), "app-runner".into()] {
            fs::write(dir.join(old), "old").unwrap();
        }
        let (one, two) = (Copied::new(&exe), Copied::new(&exe));
        one.take(&exe).unwrap();
        two.take(&exe).unwrap();
        one.take(&exe).unwrap();
        let names = || { let mut n: Vec<String> = fs::read_dir(&*dir).unwrap().flatten().map(|e| e.file_name().to_string_lossy().into_owned()).collect(); n.sort(); n };
        let own = |c: &Copied| c.0.file_name().unwrap().to_string_lossy().into_owned();
        let mut left = vec!["app".into(), "app-runner".into(), "app-running-1-0".into(), own(&one), own(&two)];
        left.sort();
        assert_eq!(names(), left, "the first process of all is there, and somebody else's");
        drop((one, two));
        assert_eq!(names(), ["app", "app-runner", "app-running-1-0"]);
        assert!(Copied::new(&exe).take(&dir.join("nowhere")).unwrap_err().contains("app-running-"));
    }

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
        let dir = Temp::new("lyn check outside");
        fs::create_dir_all(dir.join("ui/pages")).unwrap();
        fs::write(dir.join("lyn.json"), "{}").unwrap();
        fs::write(dir.join("ui/pages/index.lynrs"), "pub fn Index() -> Node {\n    return (<p>hi</p>);\n}\n").unwrap();
        let found = check_file(&dir.join("notes.lynrs"), "pub fn Bad() -> Node {\n    return (<div html={x}><span>bad</span></div>);\n}\n");
        assert_eq!(found.iter().map(|d| d.code.as_str()).collect::<Vec<_>>(), ["LYNRS002"]);
    }
}
