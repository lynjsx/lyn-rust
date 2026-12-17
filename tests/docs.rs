//! The code in README.md, llms.txt and docs/*.md is compiled, so the guides can't drift from the framework.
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
    let mut setup = app.files.get("setup.rs").cloned().unwrap_or_else(|| "pub fn setup(_: &mut lyn::Setup) -> Result<(), String> { Ok(()) }\n".into());
    for (i, b) in app.bodies.iter().enumerate() {
        setup.push_str(&format!("\nmod body{i} {{ use super::*; use lyn::rt::prelude::*;\npub fn body(s: &mut lyn::Setup) -> Result<(), String> {{\n{b}\nOk(()) }} }}\n"));
    }
    put("setup.rs", &setup);
    put("lyn.json", r#"{ "sources": { "ui": "app" }, "bootstrap": "setup.rs" }"#);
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
    for g in &guides {
        let of = if g.parent() == Some(root) { "root-" } else { "" };
        let name = format!("{}{}", of, g.file_stem().unwrap().to_string_lossy().to_lowercase());
        for (i, app) in apps_of(&fs::read_to_string(g).unwrap()).iter().enumerate() {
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
