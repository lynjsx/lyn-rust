//! The code in README.md, llms.txt, docs/*.md, the Admin Console's Docs tab and the texts of both pages is compiled, so the guides can't drift from the framework.
//!
//! - A ```rust block whose first line is `// some/path.lynrs` or `// some/path.rs` is that file of a small app. The same
//!   path again in a guide starts a new version of the app: the files so far, with that one replaced.
//! - Any other ```rust block is the body of a function that has what `setup()` has (`s`).
//! - A block after `<!-- no-check -->` is skipped (it shows something that doesn't compile).
//!
//! `lynrs` translates each app, and `cargo check` compiles all of them as programs of one package. To look at one, find it
//! in target/tmp/docs.

use std::collections::BTreeMap;
use std::fs;
use std::path::{Path, PathBuf};
use std::process::Command;

use lyn::compiler::LynConfig;
use lyn::native::run::Builder;

#[derive(Default, Clone)]
struct App {
    files: BTreeMap<String, String>,
    bodies: Vec<String>,
}

/// What the samples of the Docs tab find in `crate::bootstrap`.
const DB: &str = "use std::sync::OnceLock;
static DB: OnceLock<lyn::db::Connection> = OnceLock::new();
pub fn db() -> &'static lyn::db::Connection { DB.get().unwrap() }
pub fn setup(s: &mut lyn::Setup) -> Result<(), String> { let _ = DB.set(s.open_db()?); Ok(()) }";

fn apps_of(guide: &str) -> Vec<App> {
    let mut apps = vec![App::default()];
    let mut before = "";
    for (i, part) in guide.split("\n```").enumerate() {
        // (parts with an odd number are inside a block)
        if i % 2 == 0 {
            before = part;
            continue;
        }
        let Some(code) = part.strip_prefix("rust\n") else { continue };
        if before.trim_end().ends_with("<!-- no-check -->") {
            continue;
        }
        let first = code.lines().next().unwrap_or("");
        let path = first.strip_prefix("// ").filter(|p| (p.ends_with(".lynrs") || p.ends_with(".rs")) && !p.contains(' '));
        let app = apps.last_mut().unwrap();
        match path {
            Some(p) if app.files.contains_key(p) => {
                let mut next = App { files: app.files.clone(), bodies: vec![] };
                next.files.insert(p.into(), code.into());
                apps.push(next);
            }
            Some(p) => drop(app.files.insert(p.into(), code.into())),
            None => app.bodies.push(code.into()),
        }
    }
    apps.retain(|a| !a.files.is_empty() || !a.bodies.is_empty());
    apps
}

/// The samples of the Docs tab (`src/dev/admin-docs.json`), as a guide of their own.
fn console_docs(root: &Path) -> String {
    let doc = lyn::Json::parse(&fs::read_to_string(root.join("src/dev/admin-docs.json")).unwrap()).unwrap();
    let mut guide = String::new();
    for section in doc["sections"].as_array().unwrap() {
        for sample in section["html"].as_str().unwrap().split("<pre>").skip(1) {
            let code = sample.split("</pre>").next().unwrap().replace("&lt;", "<").replace("&gt;", ">").replace("&quot;", "\"").replace("&#39;", "'").replace("&amp;", "&");
            guide.push_str(&format!("\n```rust\n{code}\n```\n"));
        }
    }
    guide
}

/// The code in the texts of Studio and the Admin Console (`src/dev/port.rs`), each piece where it belongs in an app. A piece
/// that isn't known here fails: say how to compile it, or that it is no code.
fn console_texts() -> String {
    const NO_CODE: [&str; 11] = [".env", "lynrs serve --split", "lynrs queue:work", "lynrs schedule:run", "lynrs schedule:work", "LYN_SPLIT_SERVICES", ".lynrs", "/api/admin/*", "\"database\": \"database/app.sqlite\"", "#[route]", "...\" }"];
    let plain = |t: &str| t.replace("&lt;", "<").replace("&gt;", ">").replace("&quot;", "\"").replace("&amp;", "&");
    let mut pieces: Vec<String> = Vec::new();
    let mut whole = Vec::new();
    for (key, text) in [lyn::dev::port::studio_text(), lyn::dev::port::admin_text()].iter().flat_map(|t| t.as_object().unwrap().to_vec()) {
        let text = text.as_str().unwrap().to_string();
        match key.as_str() {
            "emptyCode" | "groupSnippet" => whole.push(text),
            "bundlePlaceholder" => {
                let bundle = lyn::Json::parse(&text).unwrap();
                assert_eq!((bundle["schema"].as_str(), bundle["name"].as_str()), (Some("lyn-ui/v1"), Some("MyCard")));
                whole.push(bundle["source"].as_str().unwrap().replace("...", "return (<p>{title}</p>); }"));
            }
            "discoveryAttribute" | "discoveryRegistered" | "permissionAttr" => pieces.push(text),
            _ => pieces.extend(text.split("<code>").skip(1).map(|c| plain(c.split("</code>").next().unwrap()))),
        }
    }
    for m in lyn::dev::port::builtin_middlewares().as_array().unwrap() {
        pieces.extend(m["usage"].as_str().unwrap().split("  or  ").map(str::to_string));
    }
    let (mut page, mut setup) = (String::new(), String::from(
        "let (payload, json) = (Json::Null, Json::Null);\nlet queue = s.open_queue()?;\nlet cache = lyn::cache::Cache::memory(9);\nfn clean_up() -> Result<(), String> { Ok(()) }\n\
        let mailer = lyn::mail::Mailer::log_to(\"mail.log\");\nlet message = lyn::mail::Message::new(\"a@x.test\", \"b@x.test\", \"Tea\");\n",
    ));
    for (i, p) in pieces.iter().filter(|p| !NO_CODE.contains(&p.as_str())).enumerate() {
        match p.as_str() {
            "#[service(\"billing\")]" => page.push_str(&format!("{p}\npub fn billed(n: i64) -> i64 {{ n }}\n")),
            "#[permission]" => page.push_str("#[permission(\"tea.see\")]\npub fn seen() -> i64 { 1 }\n"),
            "#[admin]" | "#[admin(...)]" => page.push_str(&format!("{}\npub fn run{i}() -> i64 {{ 1 }}\n", p.replace("...", "group = \"Tea\""))),
            a if a.starts_with("#[") => page.push_str(&format!("{a}\n#[route(\"GET\", \"/api/p{i}\")]\npub fn p{i}() -> i64 {{ 1 }}\n")),
            "<div permission=\"key\">" => page.push_str(&format!("pub fn Shown{i}() -> Node {{ return ({p}</div>); }}\n")),
            "publish(\"orders\")" => page.push_str(&format!("pub fn tell{i}() {{ {p}; }}\n")),
            "is_allowed(\"key\")" => page.push_str(&format!("pub fn Asked{i}() -> Node {{ return (<p>{{if {p} {{ \"yes\" }} else {{ \"no\" }}}}</p>); }}\n")),
            "s.admin.register(...)" => setup.push_str("s.admin.register(lyn::admin::AdminItem::new(\"tea\", \"action\", |_, _| Ok(Json::Null)));\n"),
            c if c.starts_with("cache.") => setup.push_str(&format!("let _: String = {}?;\n", c.replace("...", "Ok(\"x\".to_string())"))),
            c if c.starts_with("job.") => setup.push_str(&format!("queue.register(\"j{i}\", |job, _| {{ {c}; Ok(Json::Null) }});\n")),
            c if c.starts_with("let ") => setup.push_str(&format!("{c}\n")),
            c if c.starts_with("s.") || c.starts_with("queue.") || c.starts_with("mailer.") => setup.push_str(&format!("let _ = {};\n", c.trim_end_matches(';').replace("ConsoleUser { .. }", "ConsoleUser { id: \"1\".into(), ..Default::default() }"))),
            other => panic!("how is {other:?} compiled?"),
        }
    }
    // The two long ones: filled in as the page does it
    let empty = whole.iter().find(|w| w.contains("list_users")).unwrap().replace("{ ... }", "{ todo!() }");
    let mut group = whole.iter().find(|w| w.contains("register_group")).unwrap().clone();
    for (token, value) in [("{name}", "Tea \"x\""), ("{nameJson}", "\"Tea \\\"x\\\"\""), ("{iconJson}", "\"users\""), ("{descriptionJson}", "\"\""), ("{order}", "10"), ("{nextOrder}", "20"), ("{slug}", "tea-x"), ("{slugIdent}", "tea_x")] {
        assert!(group.contains(token), "{token}");
        group = group.replace(token, value);
    }
    assert!(!group.contains("{name") && !group.contains("Json}"));
    let (boot, more) = group.split_once("// Add another function").unwrap();
    setup.push_str(boot);
    let card = whole.iter().find(|w| w.contains("MyCard")).unwrap();
    let block = |code: &str| format!("\n```rust\n{code}\n```\n");
    [
        block(&format!("// ui/components/pieces.lynrs\n{card}\n{page}")),
        block(&format!("{}\n#[derive(Clone)]\npub struct User {{ pub name: String }}\n", empty.trim_start())),
        block(&format!("// ui/admin/tea.lynrs\n//{more}")),
        block(&setup),
    ]
    .concat()
}

/// Writes the app and returns its `main.rs`.
fn write(dir: &Path, app: &App) -> Result<PathBuf, String> {
    let _ = fs::remove_dir_all(dir);
    let put = |name: &str, text: &str| {
        let p = dir.join(name);
        fs::create_dir_all(p.parent().unwrap()).unwrap();
        fs::write(p, text).unwrap();
    };
    for (name, text) in &app.files {
        put(name, text);
    }
    if !app.files.keys().any(|f| f.ends_with(".lynrs")) {
        put("ui/pages/index.lynrs", "pub fn Index() -> Node { return (<p>hello</p>); }\n");
    }
    let boot = if app.files.contains_key("setup.rs") { "setup.rs" } else { "app/boot.rs" };
    let mut setup = app.files.get(boot).cloned().unwrap_or_else(|| "pub fn setup(_: &mut lyn::Setup) -> Result<(), String> { Ok(()) }\n".into());
    for (i, b) in app.bodies.iter().enumerate() {
        setup.push_str(&format!("\nmod body{i} {{ use super::*; use lyn::rt::prelude::*;\npub fn body(s: &mut lyn::Setup) -> Result<(), String> {{\n{b}\nOk(()) }} }}\n"));
    }
    put(boot, &setup);
    put("lyn.json", &format!(r#"{{ "bootstrap": "{boot}" }}"#));
    let (_, out) = Builder::new(dir, false)?.write(&LynConfig::load(dir))?;
    Ok(out.join("src/main.rs"))
}

#[test]
fn the_code_in_the_guides_compiles() {
    let root = Path::new(env!("CARGO_MANIFEST_DIR"));
    let tmp = Path::new(env!("CARGO_TARGET_TMPDIR")).join("docs");
    let mut guides: Vec<PathBuf> = fs::read_dir(root.join("docs")).unwrap().flatten().map(|e| e.path()).filter(|p| p.extension().is_some_and(|x| x == "md")).collect();
    guides.sort();
    guides.extend([root.join("README.md"), root.join("llms.txt")]);

    let mut manifest = String::from("[package]\nname = \"guides\"\nversion = \"0.0.0\"\nedition = \"2024\"\nautobins = false\n\n[workspace]\n\n[dependencies]\n");
    manifest.push_str(&format!("lyn-rust = {{ path = {:?} }}\n", root.to_string_lossy()));
    let mut problems = Vec::new();
    let mut texts: Vec<(String, String)> = guides
        .iter()
        .map(|g| {
            let of = if g.parent() == Some(root) { "root-" } else { "" };
            (format!("{}{}", of, g.file_stem().unwrap().to_string_lossy().to_lowercase()), fs::read_to_string(g).unwrap())
        })
        .collect();
    texts.push(("admin-docs-tab".into(), format!("\n```rust\n// app/boot.rs\n{DB}\n```\n{}", console_docs(root))));
    texts.push(("console-texts".into(), console_texts()));
    for (name, text) in &texts {
        for (i, app) in apps_of(text).iter().enumerate() {
            let name = if i == 0 { name.clone() } else { format!("{name}-{}", i + 1) };
            match write(&tmp.join(&name), app) {
                Ok(main) => manifest.push_str(&format!("\n[[bin]]\nname = {name:?}\npath = {:?}\n", main.to_string_lossy())),
                Err(e) => problems.push(format!("{name}:\n{e}")),
            }
        }
    }
    assert!(problems.is_empty(), "{}", problems.join("\n\n"));
    fs::write(tmp.join("Cargo.toml"), manifest).unwrap();
    let cargo = std::env::var("CARGO").unwrap_or_else(|_| "cargo".into());
    let done = Command::new(cargo)
        .current_dir(&tmp)
        .args(["check", "--offline", "--quiet", "--bins", "--profile", "test", "--keep-going"])
        .env("CARGO_TARGET_DIR", tmp.join("target"))
        .output()
        .unwrap();
    assert!(done.status.success(), "{}", String::from_utf8_lossy(&done.stderr));
}

/// Links between the guides, to headings too, lead somewhere, and the index and the README name every guide.
#[test]
fn the_links_between_the_guides_work() {
    let root = Path::new(env!("CARGO_MANIFEST_DIR"));
    let docs = root.join("docs");
    let anchors = |text: &str| -> Vec<String> {
        let mut code = false;
        text.lines()
            .filter(|l| {
                code ^= l.trim_start().starts_with("```");
                !code && l.starts_with('#')
            })
            .map(|l| l.trim_start_matches('#').trim().to_lowercase().chars().filter(|c| c.is_alphanumeric() || " -_".contains(*c)).collect::<String>().replace(' ', "-"))
            .collect()
    };
    let mut files: Vec<PathBuf> = fs::read_dir(&docs).unwrap().flatten().map(|e| e.path()).collect();
    let names: Vec<String> = files.iter().map(|f| f.file_name().unwrap().to_string_lossy().into_owned()).filter(|n| n != "README.md").collect();
    files.push(root.join("README.md"));
    let mut bad = Vec::new();
    for f in &files {
        let text = fs::read_to_string(f).unwrap();
        for link in text.split("](").skip(1).filter_map(|l| l.split(')').next()).filter(|l| !l.contains("://") && !l.contains(' ')) {
            let (path, anchor) = link.split_once('#').unwrap_or((link, ""));
            let to = if path.is_empty() { f.clone() } else { f.parent().unwrap().join(path) };
            if !to.exists() || (!anchor.is_empty() && !anchors(&fs::read_to_string(&to).unwrap_or_default()).iter().any(|a| a == anchor)) {
                bad.push(format!("{}: {link}", f.display()));
            }
        }
    }
    for n in &names {
        for (index, link) in [(docs.join("README.md"), format!("({n})")), (root.join("README.md"), format!("(docs/{n})"))] {
            if !fs::read_to_string(&index).unwrap().contains(&link) {
                bad.push(format!("{} doesn't name {n}", index.display()));
            }
        }
    }
    assert!(bad.is_empty(), "{}", bad.join("\n"));
}
