//! Full-featured `lynrs` Command Line Interface.
//! Commands: new, serve, check, list, compile, build, cache, clear, test, migrate*,
//! queue:*, schedule:*, split:plan, service:keygen, lsp, make*, ui:*, version, help.

use std::fs;
use std::io::Write;
use std::path::{Path, PathBuf};

use crate::compiler::{CompiledProject, LynConfig};
use crate::native::{run as native_run, settings};
use crate::crypto::random_hex;
use crate::json::Json;
use crate::lsp::LspServer;
use crate::service::SplitPlan;
use crate::ui::{UiKit, BUILTIN_COMPONENTS};

pub fn run(args: &[String], out: &mut dyn Write) -> u8 {
    if args.len() < 2 {
        let _ = print_help(out);
        return 0;
    }
    let cmd = args[1].as_str();
    let rest = &args[2..];

    if matches!(cmd, "list" | "compile" | "cache" | "build" | "split:plan") {
        if let Some(d) = broken_settings(first_positional(rest, ".")) {
            let _ = writeln!(out, "{}", native_run::show(&d));
            return 1;
        }
    }

    match cmd {
        "help" | "--help" | "-h" => {
            let _ = print_help(out);
            0
        }
        "version" | "--version" | "-v" => {
            let _ = writeln!(out, "lynrs v{} (Lyn-Rust)", env!("CARGO_PKG_VERSION"));
            0
        }
        "new" => cmd_new(rest, out),
        "check" => cmd_check(rest, out),
        "list" => cmd_list(rest, out),
        "compile" | "cache" => cmd_compile(rest, out),
        "clear" => cmd_clear(rest, out),
        "build" => cmd_build(rest, out),
        "serve" => cmd_serve(rest, out),
        "split:plan" => cmd_split_plan(rest, out),
        "service:keygen" => cmd_service_keygen(out),
        "lsp" => cmd_lsp(),
        "ui:list" => cmd_ui_list(out),
        "ui:add" => cmd_ui_add(rest, out),
        "ui:export" => cmd_ui_export(rest, out),
        "ui:install" => cmd_ui_install(rest, out),
        "make" | "make:migration" | "make:crud" => {
            cmd_make(cmd, rest, out)
        }
        "migrate" | "migrate:status" | "migrate:rollback" => cmd_migrate(cmd, rest, out),
        "queue:work" | "queue:status" | "queue:failed" | "queue:retry" | "schedule:list"
        | "schedule:run" | "schedule:work" => cmd_app(cmd, rest, out),
        "test" => cmd_test(rest, out),
        other => {
            let _ = writeln!(out, "Unknown command: {}\nRun `lynrs help` for usage.", other);
            1
        }
    }
}

fn print_help(out: &mut dyn Write) -> std::io::Result<()> {
    write!(
        out,
        r#"Lyn-Rust CLI (lynrs) — Zero-dependency full-stack JSX-in-Rust (.lynrs) framework

Usage:
  lynrs <command> [target] [options]

Commands:
  new <dir> [--minimal|--api] [--force]          Scaffold a new Lyn-Rust application
  serve [target] [--host 127.0.0.1] [--port 8080] [--reuse] [--no-hot] [--split [--replicas 1]]
                                                 Build the project's app, run it, and build it again when a file
                                                 changes; with Studio (/_lyn/studio) and Admin (/_lyn/admin).
                                                 With --no-hot, and in production, it builds and runs it once.
                                                 With --reuse, it ends well if the project is served there already
  check [target] [--full] [--format=text|github|json]
                                                 Check all .lynrs files & routes; with --full, rustc's errors too
  list [target] [--json]                         List pages, endpoints, components, RPCs, permissions & services
  compile <file|dir> [--out-rs=...] [--out-js=...]  Compile .lynrs files to Rust + JS
  build [target] [--out dist]                    Build the project's app as one optimized program: dist/app
  build [target] --debug                         Build it for a debugger: .lyn-cache/app/debug/app
  cache [target] / clear [target]                Write the app's Rust into .lyn-cache/app, or delete .lyn-cache/
  test [target]                                  The same as check --full
  migrate[:status|:rollback] [target]            Run the .sql files of database/migrations on the app's database
                                                 (DB_PATH, or app.db), list them, or undo the last batch
  queue:work|status|failed|retry [target]        Run or list the jobs of the app's queue
  schedule:list|run|work [target]                List the app's scheduled tasks, run those due now, or keep running them
  split:plan [target] [--port 8080] [--replicas 1] [--json]
                                                 Print microservice worker commands & LYN_SPLIT_SERVICES
  service:keygen                                 Generate a 256-bit INTERNAL_SERVICE_KEY / APP_SECRET
  lsp                                            Start built-in LSP 3.17 stdio Language Server
  make <folder/Name> [--island] [--force]        Write a component: ui/<folder>/<Name>.lynrs
  make:migration <name> [--force]                Write a migration
  make:crud <name> [title price:float ...]       Write a page that lists, adds, changes and deletes, and its table
  ui:list|add|export|install [--force]           Manage built-in & shareable .lyn-ui.json UI Kit components
                                                 (files that are there already stay, unless you say --force)
  version / help                                 Print version or help
"#
    )
}

/// What is wrong with the lyn.json of a project, or of the project a file is in.
fn broken_settings(target: &str) -> Option<crate::compiler::Diagnostic> {
    let p = Path::new(target);
    let dir = if p.is_file() { native_run::project_of(&fs::canonicalize(p).ok()?)? } else { p.to_path_buf() };
    settings::load(&dir).err()
}

fn has_flag(args: &[String], flag: &str) -> bool {
    args.iter().any(|a| a == flag)
}

fn flag_value<'a>(args: &'a [String], flag: &str) -> Option<&'a str> {
    for (i, a) in args.iter().enumerate() {
        if a == flag && i + 1 < args.len() {
            return Some(args[i + 1].as_str());
        }
        if let Some(rest) = a.strip_prefix(&format!("{}=", flag)) {
            return Some(rest);
        }
    }
    None
}

fn first_positional<'a>(args: &'a [String], default_val: &'a str) -> &'a str {
    let mut skip = false;
    for a in args {
        if skip {
            skip = false;
            continue;
        }
        if a.starts_with("--") {
            if !a.contains('=')
                && matches!(
                    a.as_str(),
                    "--host"
                        | "--port"
                        | "--replicas"
                        | "--service"
                        | "--format"
                        | "--out"
                        | "--out-rs"
                        | "--out-js"
                        | "--queue"
                        | "--max"
                )
            {
                skip = true;
            }
            continue;
        }
        return a.as_str();
    }
    default_val
}

/// Debugging in VS Code: see docs/editors.md.
const VSCODE: [(&str, &str); 3] = [
    ("launch.json", include_str!("vscode/launch.json")),
    ("tasks.json", include_str!("vscode/tasks.json")),
    ("settings.json", include_str!("vscode/settings.json")),
];

fn cmd_new(args: &[String], out: &mut dyn Write) -> u8 {
    new_app(args, random_hex(32), out)
}

fn new_app(args: &[String], secret: std::io::Result<String>, out: &mut dyn Write) -> u8 {
    let dir = first_positional(args, "");
    if dir.is_empty() {
        let _ = writeln!(out, "Usage: lynrs new <dir> [--minimal|--api] [--force]");
        return 1;
    }
    let force = has_flag(args, "--force");
    let preset = if has_flag(args, "--minimal") {
        "minimal"
    } else if has_flag(args, "--api") {
        "api"
    } else {
        "fullstack"
    };

    let root = Path::new(dir);
    if root.exists() && !force {
        if fs::read_dir(root).map(|mut d| d.next().is_some()).unwrap_or(false) {
            let _ = writeln!(out, "Directory '{}' already exists and is not empty (pass --force).", dir);
            return 1;
        }
    }

    // (never a secret that others could know)
    let app_secret = match secret {
        Ok(s) => s,
        Err(e) => {
            let _ = writeln!(out, "[lynrs] could not make a secret for {}/.env: {}", dir, e);
            return 1;
        }
    };
    let mut failed = Vec::new();
    let mut write = |name: &str, text: &str| {
        if let Err(e) = write_new(&root.join(name), text, true) {
            failed.push(e);
        }
    };
    write(
        "lyn.json",
        "{\n  \"sources\": { \"ui\": \"app\" },\n  \"cache\": \".lyn-cache\",\n  \"pages\": \"ui/pages\",\n  \"public\": \"public\",\n  \"navigation\": \"spa\"\n}\n",
    );
    write(".env", &format!("LYN_ENV=development\nAPP_SECRET={}\n", app_secret));
    write(
        ".gitignore",
        ".env\n.env.*\n!.env.example\n*.db\n*.db-shm\n*.db-wal\n*.sqlite\n*.pem\n*.key\n.lyn-cache/\n/storage/\n/target/\n",
    );
    write(
        "public/style.css",
        "body{font-family:system-ui,sans-serif;max-width:860px;margin:2rem auto;padding:0 1rem;color:#0f172a}button{padding:.5rem 1rem;border-radius:6px;border:1px solid #cbd5e1;cursor:pointer}\n",
    );

    let index_src = match preset {
        "api" => r#"#[route("GET", "/api/health")]
pub fn health() -> &'static str {
    "ok"
}

#[route("GET", "/")]
pub fn Index() -> Node {
    return (
        <main>
            <h1>Lyn-Rust API Starter</h1>
            <p>Check <code>/api/health</code> or open <code>/_lyn/studio</code>.</p>
        </main>
    );
}
"#,
        "minimal" => r#"#[route("GET", "/")]
pub fn Index() -> Node {
    let mut count = state(0);
    return (
        <main>
            <h1>Hello Lyn-Rust (.lynrs)</h1>
            <p>Count: {count}</p>
            <button onClick={|| count += 1}>Increment</button>
        </main>
    );
}
"#,
        _ => r#"pub fn save_name(name: &str) -> String {
    format!("Saved {}!", name.to_uppercase())
}

#[route("GET", "/")]
pub fn Index() -> Node {
    let mut name = state("Rustacean");
    let mut status = state("");
    return (
        <main>
            <h1>Hello, {name}!</h1>
            <input value={name} onInput={|e| name = e.target.value} />
            <button onClick={|| status = save_name(name)}>Save via RPC</button>
            <p>{status}</p>
        </main>
    );
}
"#,
    };
    write("ui/pages/index.lynrs", index_src);
    // (a project's own stay, with --force too)
    for (name, text) in VSCODE {
        let path = root.join(".vscode").join(name);
        if !path.exists() {
            if let Err(e) = write_new(&path, text, false) {
                failed.push(e);
            }
        }
    }
    if let Some(e) = failed.first() {
        let _ = writeln!(out, "[lynrs] {}", e);
        return 1;
    }
    let _ = writeln!(out, "Scaffolded Lyn-Rust ({}) project in {}", preset, dir);
    0
}

fn cmd_check(args: &[String], out: &mut dyn Write) -> u8 {
    let target = first_positional(args, ".");
    let format = flag_value(args, "--format").unwrap_or("text");
    let path = Path::new(target);

    if !path.exists() {
        let _ = writeln!(out, "[lynrs] there is no {}", target);
        return 1;
    }
    let (files_checked, diagnostics) = if path.is_file() {
        let src = match fs::read_to_string(path) {
            Ok(s) => s,
            Err(e) => {
                let _ = writeln!(out, "[lynrs] {}: {}", target, e);
                return 1;
            }
        };
        (1usize, native_run::check_file(&fs::canonicalize(path).unwrap_or_else(|_| path.to_path_buf()), &src))
    } else if let Some(d) = broken_settings(target) {
        (0, vec![d])
    } else {
        let proj = CompiledProject::scan_and_compile(path);
        if proj.files.is_empty() {
            let _ = writeln!(out, "[lynrs] there are no .lynrs files in {}", target);
            return 1;
        }
        let mut found = proj.diagnostics;
        if has_flag(args, "--full") && found.is_empty() {
            let checked = native_run::Builder::new(path, false).map_err(|e| {
                let _ = writeln!(out, "[lynrs] {}", e);
            });
            let Ok(b) = checked else { return 1 };
            if let Err(errors) = b.check(&proj.config) {
                if format == "text" {
                    for e in &errors {
                        let _ = writeln!(out, "{}\n", e.text);
                    }
                    return 1;
                }
                found = errors.iter().map(native_run::RustError::diagnostic).collect();
            }
        }
        (proj.files.len(), found)
    };

    if format == "json" {
        let arr: Vec<Json> = diagnostics
            .iter()
            .map(|d| {
                Json::from_pairs([
                    ("file", Json::from(d.file.as_str())),
                    ("line", Json::Int(d.line as i64)),
                    ("col", Json::Int(d.col as i64)),
                    ("severity", Json::from(d.severity.as_str())),
                    ("code", Json::from(d.code.as_str())),
                    ("message", Json::from(d.message.as_str())),
                ])
            })
            .collect();
        let obj = Json::from_pairs([
            ("filesChecked", Json::Int(files_checked as i64)),
            ("errorCount", Json::Int(diagnostics.len() as i64)),
            ("diagnostics", Json::Array(arr)),
        ]);
        let _ = writeln!(out, "{}", obj.to_json_string());
    } else if format == "github" {
        for d in &diagnostics {
            let _ = writeln!(
                out,
                "::{} file={},line={},col={},title={}::{}",
                d.severity.as_str(),
                d.file,
                d.line,
                d.col,
                d.code,
                d.message
            );
        }
    } else if diagnostics.is_empty() {
        let _ = writeln!(out, "OK: checked {} .lynrs file(s), 0 problems.", files_checked);
    } else {
        for d in &diagnostics {
            let _ = writeln!(
                out,
                "{}",
                native_run::show(d)
            );
        }
    }

    if diagnostics
        .iter()
        .any(|d| d.severity == crate::compiler::DiagnosticSeverity::Error)
    {
        1
    } else {
        0
    }
}

fn cmd_list(args: &[String], out: &mut dyn Write) -> u8 {
    let target = first_positional(args, ".");
    let proj = CompiledProject::scan_and_compile(target);

    if has_flag(args, "--json") {
        let pages: Vec<Json> = proj
            .pages
            .iter()
            .map(|p| {
                Json::from_pairs([
                    ("method", Json::from(p.method.as_str())),
                    ("path", Json::from(p.route_path.as_str())),
                    ("component", Json::from(p.component.as_str())),
                    ("file", Json::from(p.source_file.as_str())),
                    ("interactive", Json::Bool(p.is_interactive)),
                ])
            })
            .collect();
        let rpcs: Vec<Json> = proj
            .rpcs
            .iter()
            .map(|f| {
                Json::from_pairs([
                    ("name", Json::from(f.name.as_str())),
                    ("file", Json::from(f.source_file.as_str())),
                    ("service", f.service.as_deref().map(Json::from).unwrap_or(Json::Null)),
                ])
            })
            .collect();
        let endpoints: Vec<Json> = proj
            .endpoints
            .iter()
            .map(|e| {
                Json::from_pairs([
                    ("method", Json::from(e.method.as_str())),
                    ("path", Json::from(e.path.as_str())),
                    ("function", Json::from(e.fn_name.as_str())),
                    ("file", Json::from(e.source_file.as_str())),
                ])
            })
            .collect();
        let perms: Vec<Json> = proj
            .permissions
            .iter()
            .map(|p| Json::from_pairs([("key", Json::from(p.key.as_str())), ("file", Json::from(p.source_file.as_str()))]))
            .collect();
        let obj = Json::from_pairs([
            ("pages", Json::Array(pages)),
            ("endpoints", Json::Array(endpoints)),
            ("rpcs", Json::Array(rpcs)),
            ("permissions", Json::Array(perms)),
            ("services", Json::from(proj.services)),
        ]);
        let _ = writeln!(out, "{}", obj.to_json_string());
        return 0;
    }

    let _ = writeln!(out, "Pages ({}):", proj.pages.len());
    for p in &proj.pages {
        let _ = writeln!(
            out,
            "  {:6} {:24} -> {} ({}, {})",
            p.method,
            p.route_path,
            p.component,
            p.source_file,
            if p.is_interactive { "island" } else { "0-JS static" }
        );
    }
    let _ = writeln!(out, "\nEndpoints ({}):", proj.endpoints.len());
    for e in &proj.endpoints {
        let _ = writeln!(out, "  {:6} {:24} -> {} ({})", e.method, e.path, e.fn_name, e.source_file);
    }
    let _ = writeln!(out, "\nServer RPCs ({}):", proj.rpcs.len());
    for f in &proj.rpcs {
        let _ = writeln!(
            out,
            "  {} ({}) {}",
            f.name,
            f.source_file,
            f.service.as_deref().map(|x| format!("[service: {}]", x)).unwrap_or_default()
        );
    }
    let _ = writeln!(out, "\nPermissions ({}):", proj.permissions.len());
    for p in &proj.permissions {
        let _ = writeln!(out, "  {} ({})", p.key, p.source_file);
    }
    let _ = writeln!(out, "\nServices ({}): {:?}", proj.services.len(), proj.services);
    0
}

fn cmd_compile(args: &[String], out: &mut dyn Write) -> u8 {
    let target = first_positional(args, ".");
    let p = Path::new(target);
    if p.is_file() {
        let Ok(src) = fs::read_to_string(p) else {
            let _ = writeln!(out, "File not found: {}", target);
            return 1;
        };
        let full = fs::canonicalize(p).unwrap_or_else(|_| p.to_path_buf());
        let dir = native_run::project_of(&full);
        return compile_own_file(&full, dir.as_deref(), &src, args, out);
    }
    let config = LynConfig::load(p);
    match native_run::Builder::new(p, false).and_then(|b| b.write(&config)) {
        Ok((app, dir)) => {
            let _ = writeln!(out, "Compiled {} .lynrs file(s) -> {}", app.files.len(), dir.display());
            0
        }
        Err(e) => {
            let _ = writeln!(out, "{}", e);
            1
        }
    }
}

/// `lynrs compile file`: the Rust and the JavaScript of one file of a project.
fn compile_own_file(file: &Path, dir: Option<&Path>, src: &str, args: &[String], out: &mut dyn Write) -> u8 {
    let (sources, pages, rel) = match dir {
        Some(d) => {
            let config = LynConfig::load(d);
            let rel = file.strip_prefix(d).unwrap_or(file).to_string_lossy().replace('\\', "/");
            (native_run::sources(d, &config), native_run::pages_dir(&config), rel)
        }
        None => {
            let rel = file.file_name().map_or(String::new(), |n| n.to_string_lossy().into_owned());
            (vec![(rel.clone(), src.to_string())], String::new(), rel)
        }
    };
    let app = crate::native::codegen::translate(sources, &pages);
    let wrong: Vec<_> = app.problems.iter().filter(|p| p.file == rel).collect();
    for p in &wrong {
        let _ = writeln!(out, "{}", native_run::show(p));
    }
    let Some(i) = app.files.iter().position(|f| f.path == rel) else { return 1 };
    let names: Vec<&str> = app.files[i].funcs.iter().map(|f| f.name.as_str()).collect();
    let js: String = app.scripts.iter().filter(|s| names.contains(&s.0.as_str())).map(|s| s.1.as_str()).collect();
    if let Some(to) = flag_value(args, "--out-rs") {
        let _ = fs::write(to, &app.rust[i]);
        let _ = writeln!(out, "Wrote compiled Rust -> {}", to);
    }
    if let Some(to) = flag_value(args, "--out-js") {
        let _ = fs::write(to, &js);
        let _ = writeln!(out, "Wrote compiled JS   -> {}", to);
    }
    if flag_value(args, "--out-rs").is_none() && flag_value(args, "--out-js").is_none() {
        let _ = writeln!(out, "=== Rust ===\n{}\n=== JavaScript ===\n{}", app.rust[i], if js.is_empty() { "(none: this file is static)" } else { &js });
    }
    if wrong.is_empty() { 0 } else { 1 }
}

fn cmd_clear(args: &[String], out: &mut dyn Write) -> u8 {
    let target = Path::new(first_positional(args, "."));
    // (of another "cache" in lyn.json only what lynrs makes there: it may be a folder with more in it)
    let config = LynConfig::load(target);
    let cache = if config.cache == ".lyn-cache" { target.join(".lyn-cache") } else { target.join(&config.cache).join("app") };
    if cache.exists() {
        if let Err(e) = fs::remove_dir_all(&cache) {
            let _ = writeln!(out, "[lynrs] {}: {}", cache.display(), e);
            return 1;
        }
    }
    let _ = writeln!(out, "Cleared {}", cache.display());
    0
}

fn cmd_build(args: &[String], out: &mut dyn Write) -> u8 {
    let target = Path::new(first_positional(args, "."));
    let out_dir = PathBuf::from(flag_value(args, "--out").unwrap_or("dist"));
    let built = if has_flag(args, "--debug") { native_run::build_debug(target, out) } else { native_run::build(target, &out_dir, out) };
    built.unwrap_or_else(|e| {
        let _ = writeln!(out, "[lynrs] {}", e);
        1
    })
}

fn cmd_serve(args: &[String], out: &mut dyn Write) -> u8 {
    let target = PathBuf::from(first_positional(args, "."));
    let host = flag_value(args, "--host").unwrap_or("127.0.0.1").to_string();
    let split = match replicas(args) {
        Ok(n) => has_flag(args, "--split").then_some(n),
        Err(e) => {
            let _ = writeln!(out, "[lynrs] {}", e);
            return 1;
        }
    };
    let opts = native_run::ServeOptions { host, port: flag_value(args, "--port").map(str::to_string), hot: !has_flag(args, "--no-hot"), reuse: has_flag(args, "--reuse"), split };
    native_run::serve(&target, &opts, out).unwrap_or_else(|e| {
        let _ = writeln!(out, "[lynrs] {}", e);
        1
    })
}

fn replicas(args: &[String]) -> Result<usize, String> {
    match flag_value(args, "--replicas").map(str::parse) {
        None => Ok(1),
        Some(Ok(n @ 1..=64)) => Ok(n),
        Some(_) => Err("--replicas needs a number from 1 to 64".into()),
    }
}

fn cmd_split_plan(args: &[String], out: &mut dyn Write) -> u8 {
    let target = first_positional(args, ".");
    let port: u16 = flag_value(args, "--port").and_then(|s| s.parse().ok()).unwrap_or(8080);
    let proj = CompiledProject::scan_and_compile(target);
    let plan = match replicas(args).and_then(|n| SplitPlan::build(&proj.services, port, n)) {
        Ok(p) => p,
        Err(e) => {
            let _ = writeln!(out, "[lynrs] {}", e);
            return 1;
        }
    };

    if has_flag(args, "--json") {
        let obj = Json::from_pairs([
            ("gatewayPort", Json::Int(plan.gateway_port as i64)),
            ("replicas", Json::Int(plan.replicas as i64)),
            ("LYN_SPLIT_SERVICES", Json::from(plan.split_env.as_str())),
        ]);
        let _ = writeln!(out, "{}", obj.to_json_string());
    } else {
        let _ = writeln!(out, "Gateway: http://127.0.0.1:{}", plan.gateway_port);
        let _ = writeln!(out, "LYN_SPLIT_SERVICES=\"{}\"", plan.split_env);
        for (svc, ports) in &plan.services {
            for p in ports {
                let _ = writeln!(out, "  LYN_SERVICE={} lynrs serve {} --port {}", svc, target, p);
            }
        }
    }
    0
}

fn cmd_service_keygen(out: &mut dyn Write) -> u8 {
    match random_hex(32) {
        Ok(k) => {
            let _ = writeln!(out, "INTERNAL_SERVICE_KEY={}", k);
            0
        }
        Err(e) => {
            let _ = writeln!(out, "Keygen failed: {}", e);
            1
        }
    }
}

fn cmd_lsp() -> u8 {
    let mut server = LspServer::new();
    match server.run_stdio() {
        Ok(()) => 0,
        Err(_) => 1,
    }
}

fn cmd_ui_list(out: &mut dyn Write) -> u8 {
    let _ = writeln!(out, "Built-in Lyn-Rust UI Kit components:");
    for c in BUILTIN_COMPONENTS {
        let _ = writeln!(out, "  {:14} [{:10}] {}", c.name, c.category, c.description);
    }
    0
}

fn cmd_ui_add(args: &[String], out: &mut dyn Write) -> u8 {
    let name = first_positional(args, "");
    if name.is_empty() {
        let _ = writeln!(out, "Usage: lynrs ui:add <ComponentName> [--force]");
        return 1;
    }
    match UiKit::add_to_project(Path::new("."), name, has_flag(args, "--force")) {
        Ok(dest) => {
            let _ = writeln!(out, "Added UI Kit component -> {}", dest);
            0
        }
        Err(e) => {
            let _ = writeln!(out, "Error: {}", e);
            1
        }
    }
}

fn cmd_ui_export(args: &[String], out: &mut dyn Write) -> u8 {
    if args.len() < 2 {
        let _ = writeln!(out, "Usage: lynrs ui:export <component.lynrs> <out.lyn-ui.json>");
        return 1;
    }
    match UiKit::export_bundle(Path::new("."), &args[0], Path::new(&args[1])) {
        Ok(_) => {
            let _ = writeln!(out, "Exported bundle -> {}", args[1]);
            0
        }
        Err(e) => {
            let _ = writeln!(out, "Error: {}", e);
            1
        }
    }
}

fn cmd_ui_install(args: &[String], out: &mut dyn Write) -> u8 {
    let bundle = first_positional(args, "");
    if bundle.is_empty() {
        let _ = writeln!(out, "Usage: lynrs ui:install <bundle.lyn-ui.json>");
        return 1;
    }
    match UiKit::install_bundle(Path::new("."), Path::new(bundle), has_flag(args, "--force")) {
        Ok(dest) => {
            let _ = writeln!(out, "Installed component -> {}", dest);
            0
        }
        Err(e) => {
            let _ = writeln!(out, "Error: {}", e);
            1
        }
    }
}

fn cmd_make(cmd: &str, args: &[String], out: &mut dyn Write) -> u8 {
    let name = first_positional(args, "");
    if name.is_empty() {
        let _ = writeln!(out, "Usage: lynrs {} <Name> [--force]", cmd);
        return 1;
    }
    let force = has_flag(args, "--force");
    match cmd {
        "make:crud" => match UiKit::generate_crud_with(Path::new("."), name, &args.iter().filter(|a| !a.starts_with("--")).skip(1).cloned().collect::<Vec<_>>(), force) {
            Ok(files) => {
                for f in files {
                    let _ = writeln!(out, "Wrote {}", f);
                }
                0
            }
            Err(e) => {
                let _ = writeln!(out, "Error: {}", e);
                1
            }
        },
        "make:migration" => {
            let table = name.to_ascii_lowercase();
            let r = plain(&table).and_then(|_| {
                let path = Path::new("database/migrations").join(format!("{}_{}.sql", crate::http::middleware::now_unix(), table));
                let text = format!("-- {0}\nCREATE TABLE {0} (\n    id INTEGER PRIMARY KEY AUTOINCREMENT\n);\n\n-- down\nDROP TABLE {0};\n", table);
                write_new(&path, &text, force).map(|_| path)
            });
            made("migration", r, out)
        }
        _ => {
            let r = name.split('/').try_for_each(plain).and_then(|_| {
                let path = Path::new("ui").join(format!("{}.lynrs", name));
                let last = name.rsplit('/').next().unwrap_or("");
                let comp = format!("{}{}", last[..1].to_ascii_uppercase(), &last[1..]);
                let text = if has_flag(args, "--island") {
                    format!("pub fn {0}() -> Node {{\n    let mut count = state(0);\n    return (<section><h2>{0}</h2><button onClick={{|| count += 1}}>{{count}}</button></section>);\n}}\n", comp)
                } else {
                    format!("pub fn {0}() -> Node {{\n    return (<section><h2>{0}</h2></section>);\n}}\n", comp)
                };
                write_new(&path, &text, force).map(|_| path)
            });
            made("component", r, out)
        }
    }
}

/// Whether a name can be one of a file, a table and a function: a letter, then letters, digits and _.
fn plain(name: &str) -> Result<(), String> {
    if name.starts_with(|c: char| c.is_ascii_alphabetic()) && name.chars().all(|c| c.is_ascii_alphanumeric() || c == '_') {
        Ok(())
    } else {
        Err(format!("{:?} can't be a name: use letters, digits and _", name))
    }
}

/// Writes a file that isn't there yet, with the folders it is in.
fn write_new(path: &Path, text: &str, force: bool) -> Result<(), String> {
    if !force && path.exists() {
        return Err(format!("{} is already there (--force writes over it)", path.display()));
    }
    let failed = |e: std::io::Error| format!("{}: {}", path.display(), e);
    if let Some(d) = path.parent() {
        fs::create_dir_all(d).map_err(failed)?;
    }
    fs::write(path, text).map_err(failed)
}

fn made(what: &str, r: Result<PathBuf, String>, out: &mut dyn Write) -> u8 {
    let (code, text) = match r {
        Ok(p) => (0, format!("Created {} -> {}", what, p.display())),
        Err(e) => (1, format!("[lynrs] {}", e)),
    };
    let _ = writeln!(out, "{}", text);
    code
}

fn said(r: Result<u8, String>, out: &mut dyn Write) -> u8 {
    r.unwrap_or_else(|e| {
        let _ = writeln!(out, "[lynrs] {}", e);
        1
    })
}

fn cmd_migrate(cmd: &str, args: &[String], out: &mut dyn Write) -> u8 {
    let r = native_run::migrate(Path::new(first_positional(args, ".")), cmd, out);
    said(r, out)
}

/// The app's own jobs and tasks: `cmd` and its options are passed on to the app.
fn cmd_app(cmd: &str, args: &[String], out: &mut dyn Write) -> u8 {
    let target = first_positional(args, ".");
    let mut pass = vec![cmd.to_string()];
    pass.extend(args.iter().filter(|a| a.as_str() != target).cloned());
    let r = native_run::command(Path::new(target), &pass, out);
    said(r, out)
}

fn cmd_test(args: &[String], out: &mut dyn Write) -> u8 {
    let mut args = args.to_vec();
    args.push("--full".into());
    cmd_check(&args, out)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::config::Env;

    #[test]
    fn no_app_gets_a_secret_that_others_know() {
        let dir = std::env::temp_dir().join(format!("lyn_new_{}", std::process::id()));
        let args = [dir.to_string_lossy().into_owned()];
        let mut out = Vec::new();
        assert_eq!(new_app(&args, Err(std::io::Error::other("no random numbers")), &mut out), 1);
        assert!(String::from_utf8_lossy(&out).contains("no random numbers") && !dir.exists());
        // (and one that was made that way isn't taken in production)
        assert!(Env::check_secret(&"0".repeat(64), true).is_err());
    }
}
