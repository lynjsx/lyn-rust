//! Full-featured `lynrs` Command Line Interface.
//! Commands: new, serve, check, list, compile, build, cache, clear, test, migrate*,
//! queue:*, schedule:*, split:plan, service:keygen, lsp, make*, ui:*, version, help.

use std::collections::BTreeSet;
use std::fs;
use std::io::Write;
use std::path::{Path, PathBuf};
use std::sync::Arc;

use crate::admin::{AdminOptions, AdminPanel};
use crate::auth::Permissions;
use crate::compiler::{compile_source, render_component_ssr_ext, CompiledProject, LynConfig, SsrRenderOpts};
use crate::native::{run as native_run, settings};
use crate::config::Env;
use crate::core::escape_attr_into;
use crate::crypto::random_hex;
use crate::demo::{DemoRuntime, PageSsrDecision};
use crate::dev::{HmrHub, Profiler, Studio};
use crate::http::{serve_blocking, App, ListenOptions, Response, Route};
use crate::json::Json;
use crate::live::LiveHub;
use crate::lsp::LspServer;
use crate::queue::Queue;
use crate::runtime::{build_inline_extensions, runtime_version, script_url, FeatureFlags};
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
  new <dir> [--minimal|--api|--saas] [--force]   Scaffold a new Lyn-Rust application
  serve [target] [--host 127.0.0.1] [--port 8080] [--no-hot]
                                                 Build the project's app, run it, and build it again when a file
                                                 changes; with Studio (/_lyn/studio) and Admin (/_lyn/admin)
  check [target] [--full] [--format=text|github|json]
                                                 Check all .lynrs files & routes; with --full, rustc's errors too
  list [target] [--json]                         List pages, endpoints, components, RPCs, permissions & services
  compile <file|dir> [--out-rs=...] [--out-js=...]  Compile .lynrs files to Rust + JS
  build [target] [--out dist]                    Build the project's app as one optimized program: dist/app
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
  make <Folder/Name> [--island]                  Generate a .lynrs component
  make:migration|crud <Name>                     Write a migration, or a page with its functions
  ui:list|add|export|install                     Manage built-in & shareable .lyn-ui.json UI Kit components
  version / help                                 Print version or help
"#
    )
}

/// What is wrong with the lyn.json of a project, or of the project a file is in.
fn broken_settings(target: &str) -> Option<crate::compiler::jsx_parser::Diagnostic> {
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

fn cmd_new(args: &[String], out: &mut dyn Write) -> u8 {
    new_app(args, random_hex(32), out)
}

fn new_app(args: &[String], secret: std::io::Result<String>, out: &mut dyn Write) -> u8 {
    let dir = first_positional(args, "");
    if dir.is_empty() {
        let _ = writeln!(out, "Usage: lynrs new <dir> [--minimal|--api|--saas] [--force]");
        return 1;
    }
    let force = has_flag(args, "--force");
    let preset = if has_flag(args, "--minimal") {
        "minimal"
    } else if has_flag(args, "--api") {
        "api"
    } else if has_flag(args, "--saas") {
        "saas"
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
    let _ = fs::create_dir_all(root.join("ui/pages"));
    let _ = fs::create_dir_all(root.join("public"));
    let _ = fs::write(
        root.join("lyn.json"),
        "{\n  \"sources\": { \"ui\": \"app\" },\n  \"cache\": \".lyn-cache\",\n  \"pages\": \"ui/pages\",\n  \"public\": \"public\",\n  \"navigation\": \"spa\"\n}\n",
    );
    let _ = fs::write(
        root.join(".env"),
        format!("LYN_ENV=development\nAPP_SECRET={}\n", app_secret),
    );
    let _ = fs::write(
        root.join(".gitignore"),
        ".env\n.env.*\n!.env.example\n*.db\n*.db-shm\n*.db-wal\n*.sqlite\n*.pem\n*.key\n.lyn-cache/\n/storage/\n/target/\n",
    );
    let _ = fs::write(
        root.join("public/style.css"),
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
    let _ = fs::write(root.join("ui/pages/index.lynrs"), index_src);
    let _ = writeln!(out, "Scaffolded Lyn-Rust ({}) project in {}", preset, dir);
    0
}

fn cmd_check(args: &[String], out: &mut dyn Write) -> u8 {
    let target = first_positional(args, ".");
    let format = flag_value(args, "--format").unwrap_or("text");
    let path = Path::new(target);

    let (files_checked, diagnostics) = if path.is_file() {
        let src = fs::read_to_string(path).unwrap_or_default();
        (1usize, native_run::check_file(&fs::canonicalize(path).unwrap_or_else(|_| path.to_path_buf()), &src))
    } else if let Some(d) = broken_settings(target) {
        (0, vec![d])
    } else {
        let proj = CompiledProject::scan_and_compile(path);
        let mut found = proj.diagnostics;
        if has_flag(args, "--full") && found.is_empty() && proj.config.demo.is_none() {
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
            .map(|(n, f, s)| {
                Json::from_pairs([
                    ("name", Json::from(n.as_str())),
                    ("file", Json::from(f.as_str())),
                    ("service", s.as_deref().map(Json::from).unwrap_or(Json::Null)),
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
    let _ = writeln!(out, "\nServer RPCs ({}):", proj.rpcs.len());
    for (n, f, s) in &proj.rpcs {
        let _ = writeln!(
            out,
            "  {} ({}) {}",
            n,
            f,
            s.as_deref().map(|x| format!("[service: {}]", x)).unwrap_or_default()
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
        if dir.as_ref().is_none_or(|d| LynConfig::load(d).demo.is_none()) {
            return compile_own_file(&full, dir.as_deref(), &src, args, out);
        }
        let cf = compile_source(&src, target);
        if let Some(rs_out) = flag_value(args, "--out-rs") {
            let _ = fs::write(rs_out, &cf.rs_code);
            let _ = writeln!(out, "Wrote compiled Rust -> {}", rs_out);
        }
        if let Some(js_out) = flag_value(args, "--out-js") {
            let _ = fs::write(js_out, &cf.js_code);
            let _ = writeln!(out, "Wrote compiled JS   -> {}", js_out);
        }
        if flag_value(args, "--out-rs").is_none() && flag_value(args, "--out-js").is_none() {
            let _ = writeln!(out, "=== Components ===\n{:?}", cf.component_names());
            let _ = writeln!(out, "\n=== Server RPCs ===\n{:?}", cf.server_rpcs);
            let _ = writeln!(out, "\n=== Compiled Rust ===\n{}", cf.rs_code);
            let _ = writeln!(
                out,
                "\n=== Compiled JS ===\n{}",
                if cf.is_static_only() { "(static, 0 bytes JS)" } else { &cf.js_code }
            );
        }
        return if cf.has_errors() { 1 } else { 0 };
    }

    let config = LynConfig::load(p);
    if config.demo.is_none() {
        return match native_run::Builder::new(p, false).and_then(|b| b.write(&config)) {
            Ok((app, dir)) => {
                let _ = writeln!(out, "Compiled {} .lynrs file(s) -> {}", app.files.len(), dir.display());
                0
            }
            Err(e) => {
                let _ = writeln!(out, "{}", e);
                1
            }
        };
    }
    let proj = CompiledProject::scan_and_compile(p);
    match proj.write_cache() {
        Ok(dir) => {
            let _ = writeln!(out, "Compiled {} .lynrs file(s) -> {}", proj.files.len(), dir.display());
            if proj.has_errors() { 1 } else { 0 }
        }
        Err(e) => {
            let _ = writeln!(out, "Cache write failed: {}", e);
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
    let cache = target.join(".lyn-cache");
    if cache.exists() {
        let _ = fs::remove_dir_all(&cache);
    }
    let _ = writeln!(out, "Cleared {}", cache.display());
    0
}

fn cmd_build(args: &[String], out: &mut dyn Write) -> u8 {
    let target = Path::new(first_positional(args, "."));
    let out_dir = PathBuf::from(flag_value(args, "--out").unwrap_or("dist"));
    if LynConfig::load(target).demo.is_none() {
        return native_run::build(target, &out_dir, out).unwrap_or_else(|e| {
            let _ = writeln!(out, "[lynrs] {}", e);
            1
        });
    }
    let proj = CompiledProject::scan_and_compile(target);
    let _ = proj.write_cache();
    let _ = fs::create_dir_all(&out_dir);
    let _ = fs::write(out_dir.join("lyn.js"), crate::runtime::LYN_JS);
    let _ = fs::write(out_dir.join("nav.js"), crate::runtime::NAV_JS);
    let _ = writeln!(
        out,
        "Built Lyn-Rust bundle ({} .lynrs files) into {}/",
        proj.files.len(),
        out_dir.display()
    );
    0
}

/// The runnable `App` of one of the bundled example apps (`"demo"` in lyn.json), whose server functions are part of
/// `lynrs` itself. Any other project is a program of its own: see `native::run`.
pub fn build_project_app(
    project_dir: &Path,
    hot: bool,
    force_production: Option<bool>,
) -> Result<(App, DemoRuntime, Permissions), String> {
    if LynConfig::load(project_dir).demo.is_none() {
        return Err(format!("{} isn't one of the bundled example apps: `lynrs serve` builds it as a program", project_dir.display()));
    }
    let env = Env::load_file(project_dir.join(".env"));
    let production = force_production.unwrap_or_else(|| env.is_production());

    // H-03: In production, require APP_SECRET >= 32 bytes!
    if production {
        let secret = env.get("APP_SECRET").unwrap_or_default();
        Env::check_secret(&secret, true)?;
    }

    let proj = CompiledProject::scan_and_compile(project_dir);
    let live = LiveHub::new();
    let db_path = project_dir.join(".lyn-demo.db");
    let queue = if let Ok(qdb) = crate::db::Connection::open_sqlite(&db_path.to_string_lossy(), true) {
        Queue::with_sqlite(qdb).unwrap_or_else(|_| Queue::memory())
    } else {
        Queue::memory()
    };
    queue.attach_live(live.clone());

    let demo = DemoRuntime::open_for_project(project_dir, live.clone(), queue.clone());
    let perms = Permissions::new();
    if let Some(db) = &demo.db {
        let _ = perms.attach_db(db.clone());
    }
    for dp in &proj.permissions {
        perms.define(
            &dp.key,
            dp.label.as_deref().unwrap_or(&dp.key),
            dp.group.as_deref().unwrap_or("App"),
            dp.description.as_deref().unwrap_or(""),
            &dp.source_file,
        );
    }

    let mut app = App::new();
    app.set_production(production);
    let pub_dir = project_dir.join(&proj.config.public);
    if pub_dir.is_dir() {
        app.set_public_dir(pub_dir.clone());
    }

    let profiler = Profiler::new();
    let p_hook = profiler.clone();
    app.set_profiler_hook(Arc::new(move |rec| p_hook.record(rec)));

    if let Some(db) = &demo.db {
        live.watch(db, "tasks", "tasks");
        live.watch(db, "roster_shifts", "roster");
        live.watch(db, "coop_loans", "coop");
    }
    let live_clone = live.clone();
    app.mount_live(Arc::new(move |req| live_clone.handle_http(req)));

    let admin_opts = AdminOptions {
        title: "Lyn-Rust Admin".to_string(),
        prefix: "/_lyn/admin".to_string(),
        production,
        allow_loopback_dev: !production,
        admin_password: env.get("LYN_ADMIN_PASSWORD").or_else(|| env.get("ADMIN_PASSWORD")),
        admin_password_hash: env.get("LYN_ADMIN_PASSWORD_HASH").or_else(|| env.get("ADMIN_PASSWORD_HASH")),
        ability: None,
        guard: None,
        allowed_hosts: Vec::new(),
        studio_url: if production { None } else { Some("/_lyn/studio".to_string()) },
    };
    let admin = AdminPanel::new(admin_opts);
    admin.attach_permissions(perms.clone());

    demo.wire(&mut app, &admin, &perms);

    let proj_arc = Arc::new(proj);
    let demo_arc = Arc::new(demo.clone());
    let perms_arc = Arc::new(perms.clone());
    let spa_nav = proj_arc.config.navigation.eq_ignore_ascii_case("spa");
    let hot_enabled = hot && !production;
    let default_css = if pub_dir.join("site.css").is_file() {
        Some("/site.css".to_string())
    } else if pub_dir.join("style.css").is_file() {
        Some("/style.css".to_string())
    } else {
        None
    };
    let has_favicon = pub_dir.join("favicon.svg").is_file();

    for page in &proj_arc.pages {
        if page.is_layout || page.is_not_found {
            continue;
        }
        let route_path = page.route_path.clone();
        let src_file = page.source_file.clone();
        let comp_name = page.component.clone();
        let proj_c = Arc::clone(&proj_arc);
        let demo_c = Arc::clone(&demo_arc);
        let perms_c = Arc::clone(&perms_arc);
        let css_c = default_css.clone();

        app.add_route(Route {
            method: page.method.clone(),
            pattern: route_path.clone(),
            name: comp_name.clone(),
            kind: "page".to_string(),
            auth_ability: None,
            permissions: Vec::new(),
            middlewares: Vec::new(),
            handler: Arc::new(move |req| {
                render_full_page_response(
                    &proj_c,
                    &route_path,
                    &src_file,
                    &comp_name,
                    req,
                    &demo_c,
                    &perms_c,
                    spa_nav,
                    hot_enabled,
                    css_c.as_deref(),
                    has_favicon,
                    200,
                )
            }),
        });
    }

    if let Some(nf_page) = proj_arc.pages.iter().find(|p| p.is_not_found) {
        let src_file = nf_page.source_file.clone();
        let comp_name = nf_page.component.clone();
        let proj_c = Arc::clone(&proj_arc);
        let demo_c = Arc::clone(&demo_arc);
        let perms_c = Arc::clone(&perms_arc);
        let css_c = default_css.clone();
        app.set_not_found(Arc::new(move |req| {
            render_full_page_response(
                &proj_c,
                "/_not_found",
                &src_file,
                &comp_name,
                req,
                &demo_c,
                &perms_c,
                spa_nav,
                hot_enabled,
                css_c.as_deref(),
                has_favicon,
                404,
            )
        }));
    }

    let admin_c = admin.clone();
    app.mount_admin("/_lyn/admin", Arc::new(move |req| admin_c.handle_http(req)));

    if !production {
        let mut studio = Studio::new(Arc::new(app.clone()), profiler, project_dir, env);
        studio.db = demo.db.clone();
        studio.queue = Some(queue);
        studio.live = Some(live);
        let studio_c = studio.clone();
        app.mount_studio(Arc::new(move |req| studio_c.handle_http(req)));

        if hot_enabled {
            let hmr = HmrHub::new(project_dir, production);
            app.mount_hmr(Arc::new(move |req| hmr.handle_http(req)));
        }
    }

    Ok((app, demo, perms))
}

#[allow(clippy::too_many_arguments)]
fn render_full_page_response(
    proj: &CompiledProject,
    route_path: &str,
    source_file: &str,
    component: &str,
    req: &crate::http::Request,
    demo: &DemoRuntime,
    perms: &Permissions,
    spa_nav: bool,
    hot: bool,
    default_css: Option<&str>,
    has_favicon: bool,
    status: u16,
) -> Response {
    let ssr_data = match demo.prepare_page(route_path, req) {
        PageSsrDecision::Response(resp) => return resp,
        PageSsrDecision::NotFound => {
            if let Some(nf_page) = proj.pages.iter().find(|p| p.is_not_found) {
                return render_full_page_response(
                    proj,
                    "/_not_found",
                    &nf_page.source_file,
                    &nf_page.component,
                    req,
                    demo,
                    perms,
                    spa_nav,
                    hot,
                    default_css,
                    has_favicon,
                    404,
                );
            }
            return Response::text(404, "Not Found");
        }
        PageSsrDecision::Render(d) => d,
    };

    let Some(cf) = proj.file_by_path(source_file) else {
        return Response::text(404, "Page not found");
    };
    let Some(fmeta) = cf.find_component(component) else {
        return Response::text(404, "Component not found");
    };

    let mut page_props = ssr_data.page_props.clone();
    for (k, v) in &req.params {
        page_props.entry(k.clone()).or_insert_with(|| Json::from(v.as_str()));
    }

    let uid = ssr_data
        .user_id
        .as_deref()
        .or(req.user_id.as_deref())
        .unwrap_or("admin@localhost");
    let perm_meta = perms.meta_permissions_json(Some(uid));
    let checker = |k: &str| perms.check(Some(uid), k);
    let components_map = proj.components_map();

    let page_opts = SsrRenderOpts {
        current_path: &req.path,
        query: &req.query,
        live_meta: ssr_data.page_live.as_ref(),
        components: Some(&components_map),
        perm_checker: Some(&checker),
    };
    let inner_html = render_component_ssr_ext(fmeta, "i1", &ssr_data.page_state, &page_props, &page_opts);

    let layout_cf = proj.layout_file();
    let has_layout = layout_cf.and_then(|l| l.primary_component()).is_some();
    let body_html = if let Some(lcf) = layout_cf {
        if let Some(layout_fn) = lcf.primary_component() {
            let layout_opts = SsrRenderOpts {
                current_path: &req.path,
                query: &req.query,
                live_meta: ssr_data.layout_live.as_ref(),
                components: Some(&components_map),
                perm_checker: Some(&checker),
            };
            let layout_html = render_component_ssr_ext(
                layout_fn,
                "layout0",
                &ssr_data.layout_state,
                &ssr_data.layout_props,
                &layout_opts,
            );
            let slot_wrapped = format!("<lyn-slot data-pe-slot=\"Layout\">{}</lyn-slot>", inner_html);
            if layout_html.contains("<lyn-slot></lyn-slot>") {
                layout_html.replace("<lyn-slot></lyn-slot>", &slot_wrapped)
            } else {
                format!("{}{}", layout_html, slot_wrapped)
            }
        } else {
            format!("<lyn-slot data-pe-slot=\"\">{}</lyn-slot>", inner_html)
        }
    } else {
        format!("<lyn-slot data-pe-slot=\"\">{}</lyn-slot>", inner_html)
    };

    // Merge features & helpers across Layout + Page + any non-page Components (like JobProgressBar)
    let mut merged_flags = FeatureFlags::default();
    let mut helper_set: BTreeSet<String> = BTreeSet::new();
    let mut layout_js = String::new();
    let mut page_and_comp_js = String::new();

    if let Some(lcf) = layout_cf {
        if !lcf.is_static_only() {
            merged_flags.merge(&lcf.features);
            for h in &lcf.used_helpers {
                helper_set.insert(h.clone());
            }
            layout_js.push_str(&lcf.js_code);
        }
    }
    if !cf.is_static_only() {
        merged_flags.merge(&cf.features);
        for h in &cf.used_helpers {
            helper_set.insert(h.clone());
        }
        page_and_comp_js.push_str(&cf.js_code);
    }
    // Include JS for reusable components referenced in the project (e.g. ui/components/*.lynrs)
    for other in &proj.files {
        if other.source_path == cf.source_path
            || layout_cf.map(|l| l.source_path.as_str()) == Some(other.source_path.as_str())
        {
            continue;
        }
        if !other.is_static_only() && other.source_path.to_ascii_lowercase().contains("components/") {
            merged_flags.merge(&other.features);
            for h in &other.used_helpers {
                helper_set.insert(h.clone());
            }
            page_and_comp_js.push_str(&other.js_code);
        }
    }

    let any_js = !layout_js.is_empty() || !page_and_comp_js.is_empty();
    let mut scripts = String::new();
    if any_js {
        scripts.push_str(&format!("<script src=\"{}\" data-lyn-runtime></script>\n", script_url("lyn.js")));
        let helpers_vec: Vec<String> = helper_set.into_iter().collect();
        merged_flags.nav = spa_nav;
        let inline_ext = build_inline_extensions(&merged_flags, &helpers_vec);
        if !inline_ext.is_empty() {
            scripts.push_str("<script data-lyn-runtime>");
            scripts.push_str(&inline_ext);
            scripts.push_str("</script>\n");
        }
        if !layout_js.is_empty() {
            scripts.push_str("<script>");
            scripts.push_str(&layout_js);
            scripts.push_str("</script>\n");
        }
        // Page & child component scripts tagged with `data-lyn-components` so `nav.js` executes them on SPA swaps
        // Also bundle page-specific extensions + helpers idempotently when navigating from a simpler page!
        if !page_and_comp_js.is_empty() {
            scripts.push_str("<script data-lyn-components>");
            if !inline_ext.is_empty() {
                scripts.push_str(&inline_ext);
            }
            scripts.push_str(&page_and_comp_js);
            scripts.push_str("</script>\n");
        }
        if spa_nav {
            scripts.push_str(&format!("<script src=\"{}\"></script>\n", script_url("nav.js")));
        }
    }
    if hot {
        scripts.push_str(&format!("<script src=\"{}\"></script>\n", script_url("hmr.js")));
    }

    let mut escaped_perms = String::new();
    escape_attr_into(&mut escaped_perms, &perm_meta);

    let mut head_extra = String::new();
    if spa_nav {
        head_extra.push_str("<meta name=\"lyn-navigation\" content=\"spa\">\n");
        // (navigation in place reloads the page when the server has another version of the runtime)
        head_extra.push_str(&format!("<meta name=\"lyn-version\" content=\"{}\">\n", runtime_version()));
        if has_layout {
            head_extra.push_str("<meta name=\"lyn-layouts\" content=\"Layout\">\n");
        }
    }
    if has_favicon && !ssr_data.extra_head.contains("favicon") {
        head_extra.push_str("<link rel=\"icon\" type=\"image/svg+xml\" href=\"/favicon.svg\">\n");
    }
    if let Some(css) = default_css {
        if !ssr_data.extra_head.contains(css) && !ssr_data.extra_head.contains("stylesheet") {
            head_extra.push_str(&format!("<link rel=\"stylesheet\" href=\"{}\">\n", css));
        }
    }
    head_extra.push_str(&ssr_data.extra_head);

    let title_str = if !ssr_data.title.is_empty() {
        ssr_data.title
    } else {
        format!("{} · Lyn-Rust", component)
    };

    let doc = format!(
        r#"<!doctype html>
<html lang="en">
<head>
<meta charset="utf-8">
<meta name="viewport" content="width=device-width,initial-scale=1">
<meta name="lyn-rpc" content="/_lyn/rpc">
<meta name="lyn-permissions" content="{}">
<title>{}</title>
{}</head>
<body>
{}
{}</body>
</html>"#,
        escaped_perms,
        crate::core::escape_html(&title_str),
        head_extra,
        body_html,
        scripts
    );
    Response::html(status, doc)
}

fn cmd_serve(args: &[String], out: &mut dyn Write) -> u8 {
    let target = PathBuf::from(first_positional(args, "."));
    let host = flag_value(args, "--host").unwrap_or("127.0.0.1").to_string();
    let port: u16 = flag_value(args, "--port")
        .and_then(|s| s.parse().ok())
        .unwrap_or(8080);
    let hot = !has_flag(args, "--no-hot");
    if LynConfig::load(&target).demo.is_none() {
        let opts = native_run::ServeOptions { host, port: flag_value(args, "--port").map(str::to_string), hot };
        return native_run::serve(&target, &opts, out).unwrap_or_else(|e| {
            let _ = writeln!(out, "[lynrs] {}", e);
            1
        });
    }

    match build_project_app(&target, hot, None) {
        Ok((app, _, _)) => {
            let mode = if app.production { "production" } else { "development" };
            let _ = writeln!(out, "Lyn-Rust ({}) serving {} on http://{}:{}", mode, target.display(), host, port);
            if !app.production {
                let _ = writeln!(out, "  Studio: http://{}:{}/_lyn/studio", host, port);
                let _ = writeln!(out, "  Admin:  http://{}:{}/_lyn/admin", host, port);
            }
            if let Err(e) = serve_blocking(
                Arc::new(app),
                ListenOptions {
                    host,
                    port,
                    ..Default::default()
                },
            ) {
                let _ = writeln!(out, "Server failed: {}", e);
                return 1;
            }
            0
        }
        Err(e) => {
            let _ = writeln!(out, "[lynrs] Startup refused: {}", e);
            1
        }
    }
}

fn cmd_split_plan(args: &[String], out: &mut dyn Write) -> u8 {
    let target = first_positional(args, ".");
    let port: u16 = flag_value(args, "--port").and_then(|s| s.parse().ok()).unwrap_or(8080);
    let replicas: usize = flag_value(args, "--replicas").and_then(|s| s.parse().ok()).unwrap_or(1);
    let proj = CompiledProject::scan_and_compile(target);
    let plan = SplitPlan::build(&proj.services, port, replicas);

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
        let _ = writeln!(out, "Usage: lynrs ui:add <ComponentName>");
        return 1;
    }
    match UiKit::add_to_project(Path::new("."), name, true) {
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
    match UiKit::install_bundle(Path::new("."), Path::new(bundle), true) {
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
        let _ = writeln!(out, "Usage: lynrs {} <Name>", cmd);
        return 1;
    }
    match cmd {
        "make:crud" => match UiKit::generate_crud(Path::new("."), name, true) {
            Ok(p) => {
                let _ = writeln!(out, "Generated CRUD page -> {}", p);
                0
            }
            Err(e) => {
                let _ = writeln!(out, "Error: {}", e);
                1
            }
        },
        "make:migration" => {
            let dir = Path::new("database/migrations");
            let _ = fs::create_dir_all(dir);
            let ts = crate::http::middleware::now_unix();
            let path = dir.join(format!("{}_{}.sql", ts, name.to_ascii_lowercase()));
            let _ = fs::write(
                &path,
                format!(
                    "-- {0}\nCREATE TABLE {1} (\n    id INTEGER PRIMARY KEY AUTOINCREMENT\n);\n\n-- down\nDROP TABLE {1};\n",
                    name,
                    name.to_ascii_lowercase()
                ),
            );
            let _ = writeln!(out, "Created migration -> {}", path.display());
            0
        }
        _ => {
            let island = has_flag(args, "--island");
            let dest = PathBuf::from("ui").join(format!("{}.lynrs", name));
            if let Some(parent) = dest.parent() {
                let _ = fs::create_dir_all(parent);
            }
            let comp = Path::new(name)
                .file_stem()
                .and_then(|s| s.to_str())
                .unwrap_or("Component");
            let body = if island {
                format!(
                    "pub fn {}() -> Node {{\n    let mut count = state(0);\n    return (<section><h2>{}</h2><button onClick={{|| count += 1}}>{{count}}</button></section>);\n}}\n",
                    comp, comp
                )
            } else {
                format!(
                    "pub fn {}() -> Node {{\n    return (<section><h2>{}</h2></section>);\n}}\n",
                    comp, comp
                )
            };
            let _ = fs::write(&dest, body);
            let _ = writeln!(out, "Created component -> {}", dest.display());
            0
        }
    }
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
