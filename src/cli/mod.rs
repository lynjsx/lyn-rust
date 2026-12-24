//! Full-featured `lynrs` Command Line Interface.
//! Commands: new, serve, check, list, compile, build, cache, clear, test, migrate*,
//! queue:*, schedule:*, split:plan, service:keygen, lsp, make*, ui:*, version, help.

pub(crate) mod command_line;
mod scaffold;

use std::fs;
use std::io::Write;
use std::path::{Path, PathBuf};

use crate::compiler::{CompiledProject, LynConfig, source_file};
use crate::db::migration_files;
use crate::native::{run as native_run, settings};
use crate::crypto::random_hex;
use crate::json::Json;
use crate::lsp::LspServer;
use crate::service::SplitPlan;
use crate::ui::{crud, inside, CrudOptions, UiKit, BUILTIN_COMPONENTS};
use command_line::{app_folder, command_of, no_app, problem_with, takes_value};

pub fn run(args: &[String], out: &mut dyn Write) -> u8 {
    if args.len() < 2 {
        let _ = print_help(out);
        return 0;
    }
    let cmd = command_of(&args[1]);
    let mut rest = args[2..].to_vec();
    if cmd == "help" || rest.iter().any(|a| a == "--help" || a == "-h") {
        let _ = print_help(out);
        return 0;
    }
    if let Some(problem) = problem_with(&args[1], &rest) {
        let _ = writeln!(out, "{}", problem);
        return 1;
    }

    // The app that the command is about: in the folder that it names, or in the one where it is typed, or above it
    let named = cmd.starts_with("make:") || matches!(cmd, "ui:add" | "ui:export" | "ui:install");
    let mut root = PathBuf::from(".");
    if named || !matches!(cmd, "new" | "version" | "lsp" | "ui:list" | "service:keygen") {
        let asked = if named { "." } else { first_positional(&rest, ".") }.to_string();
        // (`check` and `compile` take a file too)
        if named || !Path::new(&asked).is_file() {
            let Some(folder) = app_folder(Path::new(&asked)) else {
                let _ = writeln!(out, "{}", no_app(Path::new(&asked)));
                return 1;
            };
            root = folder;
            if !named && root != Path::new(&asked) {
                match rest.iter_mut().find(|a| **a == asked) {
                    Some(a) => *a = root.to_string_lossy().into_owned(),
                    None => rest.insert(0, root.to_string_lossy().into_owned()),
                }
            }
        }
    }
    let rest = rest.as_slice();
    let project = match cmd {
        "list" | "compile" | "cache" | "build" | "split:plan" => Some(first_positional(rest, ".").to_string()),
        _ if named && cmd != "ui:export" => Some(root.to_string_lossy().into_owned()),
        _ => None,
    };
    if let Some((dir, read)) = project.and_then(|p| settings_of(&p)) {
        let wrong = match read {
            Err(d) => vec![d],
            // (what goes to a server isn't made with half of the settings)
            Ok(c) if matches!(cmd, "cache" | "build") && !c.problems.is_empty() => c.problems,
            Ok(c) => {
                settings::say_notices(&c, &crate::config::Env::load_file(dir.join(".env")));
                Vec::new()
            }
        };
        if !wrong.is_empty() {
            wrong.iter().for_each(|d| {
                let _ = writeln!(out, "{}", native_run::show(d));
            });
            return 1;
        }
    }

    match cmd {
        "version" => {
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
        "ui:add" => cmd_ui_add(&root, rest, out),
        "ui:export" => cmd_ui_export(&root, rest, out),
        "ui:install" => cmd_ui_install(&root, rest, out),
        "make:page" | "make:component" | "make:migration" | "make:crud" => cmd_make(&root, cmd, rest, out),
        "migrate" | "migrate:status" | "migrate:rollback" => cmd_migrate(cmd, rest, out),
        "queue:work" | "queue:status" | "queue:failed" | "queue:retry" | "schedule:list"
        | "schedule:run" | "schedule:work" => cmd_app(cmd, rest, out),
        _ => cmd_test(rest, out),
    }
}

fn print_help(out: &mut dyn Write) -> std::io::Result<()> {
    write!(
        out,
        r#"Lyn-Rust CLI (lynrs) — Zero-dependency full-stack JSX-in-Rust (.lynrs or .lrs) framework

Usage:
  lynrs <command> [target] [options]

Commands:
  new <dir> [--minimal|--api|--saas] [--ext=lynrs|lrs] [--force]
                                                 Make a new app: pages, sign-up and sign-in, a dashboard; or only
                                                 pages (--minimal), an API (--api), or projects and settings (--saas).
                                                 --ext=lrs names its source files .lrs instead of .lynrs
  serve [target] [--host 127.0.0.1] [--port N] [--no-hot] [--split [--replicas 1]]
                                                 Build the project's app, run it, and build it again when a file
                                                 changes (dev is another name); with Studio (/_lyn/studio) and Admin (/_lyn/admin).
                                                 With --no-hot, and in production, it builds and runs it once
                                                 (without --port: APP_PORT, "port" in lyn.json, or 8080)
  check [target] [--full] [--format=text|github|json]
                                                 Check all source files & routes; with --full, rustc's errors too
  list [target] [--json]                         List pages, endpoints, components, RPCs, permissions & services
  compile <file|dir> [--out-rs=...] [--out-js=...]  Compile source files to Rust + JS
  build [target] [--out dist]                    Build the project's app as one optimized program: dist/app
  cache [target] / clear [target]                Write the app's Rust into .lyn-cache/app, or delete .lyn-cache/
  test [target]                                  The same as check --full
  migrate[:status|:rollback] [target]            Run the .sql files of database/migrations on the app's database
                                                 ("database" in lyn.json, or DB_PATH), list them, or undo the last batch
  queue:work|status|failed|retry [target]        Run or list the jobs of the app's queue
  schedule:list|run|work [target]                List the app's scheduled tasks, run those due now, or keep running them
  split:plan [target] [--port 8080] [--replicas 1] [--json]
                                                 Print microservice worker commands & LYN_SPLIT_SERVICES
  service:keygen                                 Generate a 256-bit INTERNAL_SERVICE_KEY / APP_KEY
  lsp                                            Start built-in LSP 3.17 stdio Language Server
  make:page <folder/name> [--island] [--force]   Write a page: ui/pages/<folder/name>.lynrs
  make:component <Folder/Name> [--island] [--force]
                                                 Write a component: ui/components/<Folder/Name>.lynrs ("components" and
                                                 "extension" in lyn.json); make is another name
  make:migration <create_notes> [title price:float ...] [--force]
                                                 Write a migration
  make:crud <name> [title price:float ...] [--fields=title,price:float] [--public] [--auth] [--virtual] [--force]
                                                 Write a page that lists, adds, changes and deletes, and its table
  ui:list / ui:add <Name>|--all [--force]        List the components of the UI Kit; add one of them to the app, or all
  ui:export <Name> <file> / ui:install <file>    Share components as .lyn-ui.json files
                                                 (files that are there already stay, unless you say --force)
  version / help                                 Print version or help
"#
    )
}

/// The folder and the settings of a project, or of the project a file is in.
fn settings_of(target: &str) -> Option<(PathBuf, Result<LynConfig, crate::compiler::Diagnostic>)> {
    let p = Path::new(target);
    let dir = if p.is_file() { native_run::project_of(&fs::canonicalize(p).ok()?)? } else { p.to_path_buf() };
    let read = settings::load(&dir);
    Some((dir, read))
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
            skip = takes_value(a);
            continue;
        }
        return a.as_str();
    }
    default_val
}

fn cmd_new(args: &[String], out: &mut dyn Write) -> u8 {
    scaffold::new_app(args, random_hex(32), out)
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
    } else if let Err(d) = settings::load(path) {
        (0, vec![d])
    } else {
        let mut proj = CompiledProject::scan_and_compile(path);
        proj.config.problems.clear(); // (they are among the diagnostics)
        let env = crate::config::Env::load_file(path.join(".env"));
        settings::say_notices(&proj.config, &env);
        if env.readable().is_err() {
            return 1; // (an app doesn't start with it)
        }
        if proj.files.is_empty() {
            let _ = writeln!(out, "[lynrs] there are no .lynrs or .lrs files in {}", target);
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
        let _ = writeln!(out, "OK: checked {} source file(s), 0 problems.", files_checked);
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
            let _ = writeln!(out, "Compiled {} source file(s) -> {}", app.files.len(), dir.display());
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
    for (flag, what, text) in [("--out-rs", "Rust", &app.rust[i]), ("--out-js", "JS  ", &js)] {
        let Some(to) = flag_value(args, flag) else { continue };
        if let Err(e) = fs::write(to, text) {
            let _ = writeln!(out, "[lynrs] {}: {}", to, e);
            return 1;
        }
        let _ = writeln!(out, "Wrote compiled {} -> {}", what, to);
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
    native_run::build(target, &out_dir, out).unwrap_or_else(|e| {
        let _ = writeln!(out, "[lynrs] {}", e);
        1
    })
}

fn cmd_serve(args: &[String], out: &mut dyn Write) -> u8 {
    let target = PathBuf::from(first_positional(args, "."));
    let host = flag_value(args, "--host").unwrap_or("127.0.0.1").to_string();
    if let Some(port) = flag_value(args, "--port").filter(|p| p.parse::<u16>().is_err()) {
        let _ = writeln!(out, "[lynrs] --port needs a number from 1 to 65535, and {:?} isn't one", port);
        return 1;
    }
    let split = match replicas(args) {
        Ok(n) => has_flag(args, "--split").then_some(n),
        Err(e) => {
            let _ = writeln!(out, "[lynrs] {}", e);
            return 1;
        }
    };
    let opts = native_run::ServeOptions { host, port: flag_value(args, "--port").map(str::to_string), hot: !has_flag(args, "--no-hot"), split };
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

fn cmd_ui_add(root: &Path, args: &[String], out: &mut dyn Write) -> u8 {
    let name = first_positional(args, "");
    let force = has_flag(args, "--force");
    if has_flag(args, "--all") && name.is_empty() {
        for c in BUILTIN_COMPONENTS {
            let to = UiKit::place(root, c.name);
            if to.exists() && !force {
                let _ = writeln!(out, "  = {} (kept)", to.display());
                continue;
            }
            match UiKit::add_to_project(root, c.name, force) {
                Ok(dest) => drop(writeln!(out, "  + {}", dest)),
                Err(e) => {
                    let _ = writeln!(out, "Error: {}", e);
                    return 1;
                }
            }
        }
        return 0;
    }
    if name.is_empty() || has_flag(args, "--all") {
        let _ = writeln!(out, "Usage: lynrs ui:add <ComponentName>|--all [--force]");
        return 1;
    }
    match UiKit::add_to_project(root, name, force) {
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

fn cmd_ui_export(root: &Path, args: &[String], out: &mut dyn Write) -> u8 {
    if args.len() < 2 {
        let _ = writeln!(out, "Usage: lynrs ui:export <Component or its file> <out.lyn-ui.json>");
        return 1;
    }
    match UiKit::export_bundle(root, &args[0], Path::new(&args[1])) {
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

fn cmd_ui_install(root: &Path, args: &[String], out: &mut dyn Write) -> u8 {
    let bundle = first_positional(args, "");
    if bundle.is_empty() {
        let _ = writeln!(out, "Usage: lynrs ui:install <bundle.lyn-ui.json>");
        return 1;
    }
    match UiKit::install_bundle(root, Path::new(bundle), has_flag(args, "--force")) {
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

fn cmd_make(root: &Path, cmd: &str, args: &[String], out: &mut dyn Write) -> u8 {
    let name = first_positional(args, "");
    if name.is_empty() {
        let _ = writeln!(out, "Usage: lynrs {} <Name> [--force]", cmd);
        return 1;
    }
    let force = has_flag(args, "--force");
    let config = LynConfig::load(root);
    match cmd {
        "make:crud" => {
            if has_flag(args, "--public") && has_flag(args, "--auth") {
                let _ = writeln!(out, "[lynrs] choose one of --public (everybody may open it) and --auth");
                return 1;
            }
            let options = CrudOptions { force, auth: has_flag(args, "--auth"), virtual_list: has_flag(args, "--virtual"), public: has_flag(args, "--public") };
            match UiKit::crud(root, name, &fields_of(args), &options) {
                Ok(made) => {
                    for f in &made.files {
                        let _ = writeln!(out, "Wrote {}", f);
                    }
                    let _ = write!(out, "{}", crud::next_steps(root, &made, &options));
                    0
                }
                Err(e) => {
                    let _ = writeln!(out, "Error: {}", e);
                    1
                }
            }
        }
        "make:migration" => {
            let name = name.to_ascii_lowercase();
            let r = plain(&name).and_then(|_| {
                let folder = root.join(inside("migrations", &config.migrations)?);
                let path = folder.join(format!("{}_{}.sql", migration_files::next(&folder), name));
                let table = name.strip_prefix("create_").map_or(name.as_str(), |t| t.strip_suffix("_table").unwrap_or(t));
                let fields = fields_of(args);
                let text = if fields.is_empty() && ["add_", "alter_", "change_", "drop_", "remove_", "rename_", "update_"].iter().any(|v| name.starts_with(v)) {
                    format!("-- {}: write its SQL here\n\n-- down\n-- and here what undoes it\n", name)
                } else {
                    crud::table_sql(table, &fields)?
                };
                write_new(&path, &text, force).map(|_| path)
            });
            made("migration", r, out)
        }
        "make:page" => {
            let r = name.split('/').try_for_each(plain).and_then(|_| {
                let folder = root.join(inside("pages", &native_run::pages_dir(&config))?);
                let path = source_file::target(&folder, name, config.extension);
                let called = name.split(['/', '_']).filter(|w| !w.is_empty()).map(capital).collect::<Vec<_>>();
                let text = component(&format!("{}Page", called.concat()), "h1", &called.join(" "), has_flag(args, "--island"));
                if path.exists() && !force {
                    return Err(format!("{} is already there (--force writes over it)", path.display()));
                }
                crud::fits(root, &config, &path, &text)?;
                write_new(&path, &text, force).map(|_| path)
            });
            let code = made("page", r, out);
            if code == 0 {
                let route = name.strip_suffix("/index").unwrap_or(if name == "index" { "" } else { name });
                let _ = writeln!(out, "With lynrs serve it is http://127.0.0.1:{}/{}", config.port.unwrap_or(8080), route);
            }
            code
        }
        _ => {
            let r = name.split('/').try_for_each(plain).and_then(|_| {
                let ui = config.sources.keys().next().map_or("ui", String::as_str);
                let components = root.join(inside("components", &config.components)?);
                // (a team's folder that is there beside the components, such as ui/billing, gets its own)
                let team = name.split_once('/').filter(|(f, _)| {
                    let beside = root.join(ui).join(f);
                    beside == components || beside.is_dir() && !components.join(f).is_dir()
                });
                let folder = if team.is_some() { root.join(inside("sources", ui)?) } else { components };
                let path = source_file::target(&folder, name, config.extension);
                let last = capital(name.rsplit('/').next().unwrap_or(""));
                write_new(&path, &component(&last, "h2", &last, has_flag(args, "--island")), force).map(|_| path)
            });
            made("component", r, out)
        }
    }
}

/// The fields that a command names, one by one and with `--fields=title,price:float`.
fn fields_of(args: &[String]) -> Vec<String> {
    let mut all = Vec::new();
    let mut skip = false;
    for a in args {
        if std::mem::take(&mut skip) {
            continue;
        }
        if a.starts_with("--") {
            skip = takes_value(a);
        } else {
            all.push(a.clone());
        }
    }
    let list = flag_value(args, "--fields").unwrap_or("");
    all.into_iter().skip(1).chain(list.split([',', ' ']).map(String::from)).filter(|f| !f.is_empty()).collect()
}

fn capital(word: &str) -> String {
    format!("{}{}", word[..1].to_ascii_uppercase(), &word[1..])
}

/// A page, whose heading is an `h1`, or another component.
fn component(name: &str, heading: &str, title: &str, island: bool) -> String {
    let own_title = if heading == "h1" { format!("    Page::title({:?});\n", title) } else { String::new() };
    let (state, button) = if island { ("    let mut count = state(0);\n", "<button onClick={|| count += 1}>{count}</button>") } else { ("", "") };
    format!("pub fn {name}() -> Node {{\n{own_title}{state}    return (<section><{heading}>{title}</{heading}>{button}</section>);\n}}\n")
}

/// Whether a name can be one of a file, a table and a function: a letter, then letters, digits and _.
fn plain(name: &str) -> Result<(), String> {
    if name.starts_with(|c: char| c.is_ascii_alphabetic()) && name.chars().all(|c| c.is_ascii_alphanumeric() || c == '_') {
        Ok(())
    } else {
        Err(format!("{:?} can't be a name: use letters, digits and _", name))
    }
}

/// Writes a file that only its owner may read, from its first byte on.
fn write_private(path: &Path, text: &str) -> Result<(), String> {
    let failed = |e: std::io::Error| format!("{}: {}", path.display(), e);
    let mut open = fs::OpenOptions::new();
    open.write(true).create_new(true);
    #[cfg(unix)]
    std::os::unix::fs::OpenOptionsExt::mode(&mut open, 0o600);
    if let Some(d) = path.parent() {
        fs::create_dir_all(d).map_err(failed)?;
    }
    match fs::remove_file(path) {
        Err(e) if e.kind() != std::io::ErrorKind::NotFound => return Err(failed(e)),
        _ => {}
    }
    open.open(path).and_then(|mut f| f.write_all(text.as_bytes())).map_err(failed)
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
        assert_eq!(scaffold::new_app(&args, Err(std::io::Error::other("no random numbers")), &mut out), 1);
        assert!(String::from_utf8_lossy(&out).contains("no random numbers") && !dir.exists());
        // (and one that was made that way isn't taken in production)
        assert!(Env::check_secret(&"0".repeat(64), true).is_err());
    }
}
