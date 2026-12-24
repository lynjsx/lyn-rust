//! The commands of `lynrs` that only read a project or write files, as somebody types them.

use std::fs;
use std::path::{Path, PathBuf};
use std::process::Command;

/// Runs `lynrs` in a folder: whether it worked, and all that it said.
fn lynrs(dir: &Path, args: &[&str]) -> (bool, String) {
    let out = Command::new(env!("CARGO_BIN_EXE_lynrs")).args(args).current_dir(dir).env_remove("DB_PATH").output().unwrap();
    (out.status.success(), format!("{}{}", String::from_utf8_lossy(&out.stdout), String::from_utf8_lossy(&out.stderr)))
}

/// A project with a page, an endpoint, a function of a service, and one that needs a permission.
fn project(name: &str) -> PathBuf {
    let dir = Path::new(env!("CARGO_TARGET_TMPDIR")).join(format!("cli {name}"));
    let _ = fs::remove_dir_all(&dir);
    fs::create_dir_all(dir.join("ui/pages")).unwrap();
    fs::write(dir.join("lyn.json"), "{}").unwrap();
    fs::write(
        dir.join("ui/pages/teas.lynrs"),
        r#"#[route("GET", "/teas")]
pub fn Teas() -> Node {
    let mut cups = state(0);
    return (<button onClick={|| cups += pour(1)}>{cups}</button>);
}

#[service("kitchen")]
#[permission("teas.pour")]
pub fn pour(cups: i64) -> i64 { cups }

#[route("GET", "/teas.json")]
pub fn all_teas() -> Json { Json::Null }

#[route("GET", "/about")]
pub fn About() -> Node { return (<p>Tea</p>); }
"#,
    )
    .unwrap();
    dir
}

/// What `lynrs list` and `lynrs split:plan` say of a project, for people and for programs.
#[test]
fn what_a_project_has() {
    let dir = project("list");
    let (fine, said) = lynrs(&dir, &["list"]);
    assert!(fine, "{said}");
    for line in ["Pages (2):", "/teas                    -> Teas (ui/pages/teas.lynrs, island)", "-> About (ui/pages/teas.lynrs, 0-JS static)", "Endpoints (1):", "/teas.json               -> all_teas", "pour (ui/pages/teas.lynrs) [service: kitchen]", "teas.pour (ui/pages/teas.lynrs)", "Services (1): [\"kitchen\"]"] {
        assert!(said.contains(line), "{line}: {said}");
    }
    // (from elsewhere, with the folder)
    let (fine, said) = lynrs(dir.parent().unwrap(), &["list", dir.to_str().unwrap(), "--json"]);
    let all = lyn::Json::parse(&said).unwrap();
    assert!(fine);
    assert_eq!(all["rpcs"].to_json_string(), r#"[{"name":"pour","file":"ui/pages/teas.lynrs","service":"kitchen"}]"#);
    assert_eq!(all["endpoints"].to_json_string(), r#"[{"method":"GET","path":"/teas.json","function":"all_teas","file":"ui/pages/teas.lynrs"}]"#);
    assert_eq!((all["permissions"][0]["key"].as_str(), all["services"].to_json_string()), (Some("teas.pour"), r#"["kitchen"]"#.to_string()));
    let pages: Vec<_> = all["pages"].as_array().unwrap().iter().map(|p| (p["component"].as_str().unwrap(), p["interactive"].as_bool().unwrap())).collect();
    assert_eq!(pages, [("Teas", true), ("About", false)]);

    let (fine, said) = lynrs(&dir, &["split:plan", "--port", "9100", "--replicas=2"]);
    assert!(fine && said.contains("Gateway: http://127.0.0.1:9100") && said.matches("LYN_SERVICE=kitchen lynrs serve . --port ").count() == 2, "{said}");
    let (fine, said) = lynrs(&dir, &["split:plan", "--json"]);
    let plan = lyn::Json::parse(&said).unwrap();
    assert!(fine && plan["gatewayPort"].as_i64() == Some(8080) && plan["LYN_SPLIT_SERVICES"].as_str().unwrap().contains("kitchen"), "{said}");
    for n in ["0", "65", "two"] {
        for command in ["split:plan", "serve"] {
            let (fine, said) = lynrs(&dir, &[command, "--replicas", n]);
            assert!(!fine && said.contains("--replicas needs a number from 1 to 64"), "{command} {n}: {said}");
        }
    }
    let (_, one) = lynrs(&dir, &["service:keygen"]);
    let key = one.trim().strip_prefix("INTERNAL_SERVICE_KEY=").unwrap();
    assert!(key.len() == 64 && key.bytes().all(|b| b.is_ascii_hexdigit()) && one != lynrs(&dir, &["service:keygen"]).1, "{one}");
}

/// `lynrs check` for people, for GitHub and for programs, of a project and of one file.
#[test]
fn what_check_says() {
    let dir = project("check");
    assert_eq!(lynrs(&dir, &["check"]), (true, "OK: checked 1 source file(s), 0 problems.\n".into()));
    assert_eq!(lynrs(&dir, &["check", "ui/pages/teas.lynrs"]), (true, "OK: checked 1 source file(s), 0 problems.\n".into()));
    let (fine, said) = lynrs(&dir, &["check", "--format", "json"]);
    assert_eq!((fine, said.trim()), (true, r#"{"filesChecked":1,"errorCount":0,"diagnostics":[]}"#));
    fs::write(dir.join("ui/pages/cup.lynrs"), "#[atuh]\npub fn fill() -> i64 { 1 }\n").unwrap();
    for target in [".", "ui/pages/cup.lynrs"] {
        let (fine, said) = lynrs(&dir, &["check", target]);
        assert!(!fine && said.contains("ui/pages/cup.lynrs:1") && said.contains("LYNRS011"), "{target}: {said}");
    }
    let (fine, said) = lynrs(&dir, &["check", "--format=github"]);
    assert!(!fine && said.starts_with("::error file=ui/pages/cup.lynrs,line=1,col=") && said.contains(",title=LYNRS011::") && said.lines().count() == 1, "{said}");
    let (fine, said) = lynrs(&dir, &["check", "--format=json"]);
    let j = lyn::Json::parse(&said).unwrap();
    assert!(!fine && j["errorCount"].as_i64() == Some(1), "{said}");
    let d = &j["diagnostics"][0];
    assert_eq!((d["file"].as_str(), d["line"].as_i64(), d["severity"].as_str(), d["code"].as_str()), (Some("ui/pages/cup.lynrs"), Some(1), Some("error"), Some("LYNRS011")));
    // What can't be checked is no "OK"
    fs::write(dir.join("ui/pages/cup.lynrs"), b"pub fn A() {} // \xff").unwrap();
    let empty = dir.join("empty");
    fs::create_dir_all(empty.join("ui")).unwrap();
    for (target, why) in [("nowhere", "there is no nowhere"), ("empty", "there are no .lynrs or .lrs files"), ("ui/pages/cup.lynrs", "UTF-8")] {
        let (fine, said) = lynrs(&dir, &["check", target]);
        assert!(!fine && said.contains(why) && !said.contains("OK"), "{target}: {said}");
    }
}

/// `lynrs compile`, `cache` and `clear`: what a source file becomes, and where it goes.
#[test]
fn what_files_become() {
    let dir = project("compile");
    let (fine, said) = lynrs(&dir, &["compile", "ui/pages/teas.lynrs"]);
    assert!(fine && said.contains("=== Rust ===") && said.contains("fn Teas") && said.contains("=== JavaScript ===") && !said.contains("this file is static"), "{said}");
    let (fine, said) = lynrs(&dir, &["compile", "ui/pages/teas.lynrs", "--out-rs", "teas.rs", "--out-js=teas.js"]);
    assert!(fine && said.contains("Wrote compiled Rust -> teas.rs") && said.contains("-> teas.js") && !said.contains("=== "), "{said}");
    let read = |f: &str| fs::read_to_string(dir.join(f)).unwrap();
    assert!(read("teas.rs").contains("fn Teas") && read("teas.js").contains("Teas"));
    for flag in ["--out-rs", "--out-js"] {
        let (fine, said) = lynrs(&dir, &["compile", "ui/pages/teas.lynrs", flag, "nowhere/teas"]);
        assert!(!fine && said.contains("nowhere/teas: ") && !said.contains("Wrote"), "{said}");
    }
    // A file that belongs to no project, and one with a mistake
    let alone = dir.parent().unwrap().join("cli-alone.lynrs");
    fs::write(&alone, "pub fn Tea() -> Node { return (<p>Tea</p>); }\n").unwrap();
    let (fine, said) = lynrs(&dir, &["compile", alone.to_str().unwrap()]);
    assert!(fine && said.contains("(none: this file is static)"), "{said}");
    fs::write(&alone, "pub fn Tea() -> Node { return (<p>Tea</b>); }\n").unwrap();
    let (fine, said) = lynrs(&dir, &["compile", alone.to_str().unwrap()]);
    assert!(!fine && said.contains("cli-alone.lynrs:1"), "{said}");
    fs::remove_file(&alone).unwrap();

    let (fine, said) = lynrs(&dir, &["cache"]);
    assert!(fine && said.contains("Compiled 1 source file(s) -> ") && dir.join(".lyn-cache/app").is_dir(), "{said}");
    assert!(lynrs(&dir, &["clear"]).0 && !dir.join(".lyn-cache").exists());
    // (of a folder that has more in it, only Lyn's part goes)
    fs::write(dir.join("lyn.json"), r#"{"cache":"tmp"}"#).unwrap();
    assert!(lynrs(&dir, &["cache"]).0 && dir.join("tmp/app").is_dir());
    fs::write(dir.join("tmp/mine"), "").unwrap();
    assert!(lynrs(&dir, &["clear"]).0 && !dir.join("tmp/app").exists() && dir.join("tmp/mine").exists());
    assert!(lynrs(&dir, &["clear"]).0, "nothing is left to delete");
}

/// Files that commands write: never over somebody's own, and where the name says.
#[test]
fn what_commands_write() {
    let dir = project("write");
    let read = |f: &str| fs::read_to_string(dir.join(f)).unwrap();
    let (fine, said) = lynrs(&dir, &["make", "billing/invoice", "--island"]);
    assert!(fine && said.contains("ui/components/billing/invoice.lynrs") && read("ui/components/billing/invoice.lynrs").contains("pub fn Invoice()") && read("ui/components/billing/invoice.lynrs").contains("state(0)"), "{said}");
    assert!(lynrs(&dir, &["make", "Price"]).0 && !read("ui/components/Price.lynrs").contains("state"));
    fs::write(dir.join("ui/components/Price.lynrs"), "pub fn Price() -> Node { return (<b>mine</b>); }\n").unwrap();
    let (fine, said) = lynrs(&dir, &["make", "Price"]);
    assert!(!fine && said.contains("--force writes over it") && read("ui/components/Price.lynrs").contains("mine"), "{said}");
    assert!(lynrs(&dir, &["make", "Price", "--force"]).0 && !read("ui/components/Price.lynrs").contains("mine"));
    for name in ["../Price", "a b", "9lives", "billing//Invoice"] {
        let (fine, said) = lynrs(&dir, &["make", name]);
        assert!(!fine && said.contains("can't be a name"), "{name}: {said}");
    }
    let (fine, said) = lynrs(&dir, &["make:migration", "Orders"]);
    assert!(fine && said.contains("_orders.sql"), "{said}");
    if cfg!(feature = "sqlite") {
        let (fine, said) = lynrs(&dir, &["migrate"]);
        assert!(fine && said.contains("_orders"), "{said}");
    }
    assert!(!lynrs(&dir, &["make:migration", "or-ders"]).0);

    // The UI kit: added, exported and taken into another project
    let (fine, said) = lynrs(&dir, &["ui:list"]);
    let name = said.lines().nth(1).unwrap().split_whitespace().next().unwrap().to_string();
    assert!(fine && said.starts_with("Built-in"));
    let (fine, said) = lynrs(&dir, &["ui:add", &name]);
    assert!(fine && said.contains(&format!("{name}.lynrs")), "{said}");
    assert!(!lynrs(&dir, &["ui:add", &name]).0 && !lynrs(&dir, &["ui:add", "Nobody"]).0);
    assert!(lynrs(&dir, &["ui:export", &name, "it.lyn-ui.json"]).0);
    let other = project("write other");
    let bundle = dir.join("it.lyn-ui.json");
    let (fine, said) = lynrs(&other, &["ui:install", bundle.to_str().unwrap()]);
    assert!(fine && said.contains("Installed component -> "), "{said}");
    assert!(!lynrs(&other, &["ui:install", bundle.to_str().unwrap()]).0 && lynrs(&other, &["ui:install", bundle.to_str().unwrap(), "--force"]).0);
    assert!(!lynrs(&other, &["ui:install", "nowhere.json"]).0 && !lynrs(&other, &["ui:export", "Nobody", "out.json"]).0);
    assert_eq!(lynrs(&other, &["check"]).0, true);

    for command in ["make", "make:migration", "make:crud", "ui:add", "ui:export", "ui:install"] {
        let (fine, said) = lynrs(&dir, &[command]);
        assert!(!fine && said.contains(&format!("Usage: lynrs {command}")), "{command}: {said}");
    }
    let (fine, said) = lynrs(&dir, &["brew"]);
    assert!(!fine && said.contains("Unknown command: brew"), "{said}");
    assert!(lynrs(&dir, &["help"]).1.contains("make:crud") && lynrs(&dir, &["version"]).1.contains(env!("CARGO_PKG_VERSION")));
}
