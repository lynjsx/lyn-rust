//! Studio and the Admin Console as every Lyn port has them: the same pages, byte for byte, and the same API
//! (lyn-php's docs/studio-api.md). The app is `tests/parity_app`, which has the standard folders.

mod common;
mod contract;

use lyn::crypto::sha256_hex;

/// The only place that has their SHA-256: `shasum -a 256 src/dev/ui/*` gives them.
const UI: [(&str, &str); 5] = [
    ("studio.html", "1af507295f019ce5d2013dccbcea52c4df0565350ab44c1b7bfd67b395355c7c"),
    ("studio-graph.js", "7fa92d536a4584e9d39c6a51505d993c2cf44e47338fc7f1133c532c4e035125"),
    ("admin.html", "f9b534977f4673dbffa9e72bfd425f4fba7b3fb0e84acf7d586c30bf368269ec"),
    ("admin-login.html", "5220f7b6c6574481085bf999c6433bf12d7172de22af5c00d9eecd8f4c4ddc14"),
    ("admin-forbidden.html", "0bed1b8ecdfe8ff33415ce8d042afc007ca486075eadeed1a5bd02b8ab32e16a"),
];

/// The pages are lyn-php's (`src/Dev/ui`), and never edited here: change them there and copy them again.
#[test]
fn the_pages_are_lyn_phps() {
    for (file, sum) in UI {
        let bytes = std::fs::read(format!("{}/src/dev/ui/{file}", env!("CARGO_MANIFEST_DIR"))).unwrap();
        assert_eq!(sha256_hex(&bytes), sum, "{file}");
    }
}

/// `lynrs` in a folder: its exit code, what it says, and what it warns of.
fn lynrs(dir: &std::path::Path, args: &[&str]) -> (i32, String, String) {
    let mut cmd = std::process::Command::new(env!("CARGO_BIN_EXE_lynrs"));
    for k in ["LYN_ENV", "APP_ENV", "APP_KEY", "APP_SECRET", "APP_NAME", "APP_PORT", "DB_PATH"] {
        cmd.env_remove(k);
    }
    let done = cmd.current_dir(dir).args(args).output().unwrap();
    (done.status.code().unwrap(), String::from_utf8_lossy(&done.stdout).into_owned(), String::from_utf8_lossy(&done.stderr).into_owned())
}

fn folder(name: &str) -> std::path::PathBuf {
    let dir = std::path::Path::new(env!("CARGO_TARGET_TMPDIR")).join("parity").join(name);
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).unwrap();
    dir
}

/// What `lynrs new` writes is the layout of every port (docs/project-structure.md), in every preset.
#[test]
fn a_new_app_has_the_standard_layout() {
    let dir = folder("new");
    let mut keys = std::collections::BTreeSet::new();
    for (name, preset, more) in [
        ("my-shop", None, &["ui/pages/login.lynrs", "ui/pages/register.lynrs", "ui/pages/dashboard.lynrs", "ui/components/sign_out.lynrs", "database/migrations/001_create_users.sql"][..]),
        ("my_small shop", Some("--minimal"), &["database/migrations/.gitkeep"]),
        ("api", Some("--api"), &["ui/api/items.lynrs", "database/migrations/001_create_items.sql"]),
    ] {
        let args: Vec<&str> = ["new", name].into_iter().chain(preset).collect();
        let (code, says, _) = lynrs(&dir, &args);
        assert_eq!(code, 0, "{says}");
        let app = dir.join(name);
        let mut found = Vec::new();
        fn walk(at: &std::path::Path, root: &std::path::Path, out: &mut Vec<String>) {
            for e in std::fs::read_dir(at).unwrap().flatten() {
                if e.path().is_dir() { walk(&e.path(), root, out) } else { out.push(e.path().strip_prefix(root).unwrap().to_string_lossy().replace('\\', "/")) }
            }
        }
        walk(&app, &app, &mut found);
        let mut want: Vec<&str> = [
            "lyn.json", ".env", ".gitignore", "app/boot.rs", "public/style.css", "ui/pages/index.lynrs", "ui/pages/layout.lynrs", "ui/pages/not_found.lynrs", "ui/components/counter.lynrs",
        ].into_iter().chain(more.iter().copied()).collect();
        (found.sort(), want.sort());
        assert_eq!(found, want, "{name}");

        let read = |f: &str| std::fs::read_to_string(app.join(f)).unwrap();
        let j = lyn::Json::parse(&read("lyn.json")).unwrap();
        let title = match name { "my-shop" => "My Shop", "api" => "Api", _ => "My Small Shop" };
        let all: Vec<String> = j.as_object().unwrap().iter().map(|(k, v)| format!("{k} {}", v.to_json_string())).collect();
        assert_eq!(all, [
            &format!("name \"{title}\""), "sources {\"ui\":\"\"}", "pages \"ui/pages\"", "components \"ui/components\"", "extension \"lynrs\"", "public \"public\"", "cache \".lyn-cache\"", "navigation \"spa\"",
            "bootstrap \"app/boot.rs\"", "database \"database/app.sqlite\"", "migrations \"database/migrations\"", "port 8080",
        ]);
        let env = read(".env");
        let key = env.lines().find_map(|l| l.strip_prefix("APP_KEY=")).unwrap();
        assert!(key.len() == 64 && key.bytes().all(|b| b.is_ascii_hexdigit()) && keys.insert(key.to_string()), "a random one for each app");
        assert!(env.contains(&format!("APP_NAME=\"{title}\"\n")) && env.contains("APP_ENV=development\n") && !env.contains("APP_SECRET"), "{env}");
        for line in [".env", ".lyn-cache/", "database/*.sqlite"] {
            assert!(read(".gitignore").lines().any(|l| l == line), "{line}");
        }
        assert!(read("app/boot.rs").contains("pub fn setup(s: &mut Setup)"));
        let (code, says, warns) = lynrs(&dir, &["check", name]);
        assert!(code == 0 && !warns.contains("is now"), "{says} {warns}");
    }
    // Not over what is there, and not with an option that isn't one
    assert_eq!(lynrs(&dir, &["new", "api"]).0, 1);
    assert_eq!((lynrs(&dir, &["new", "other", "--nonsense"]).0, dir.join("other").exists()), (1, false));
}

/// `--ext=lrs`: every source file has that extension, in every preset, and what the generators write later too.
#[test]
fn a_new_app_of_the_other_extension() {
    let dir = folder("new lrs");
    for (name, args) in [("full", &["--ext=lrs"][..]), ("small", &["--minimal", "--ext", "lrs"]), ("api", &["--api", "--ext=lrs"])] {
        let (code, says, _) = lynrs(&dir, &[&["new"], args, &[name]].concat());
        assert!(code == 0 && says.contains("+ ui/pages/index.lrs") && !says.contains(".lynrs"), "{name}: {says}");
        let app = dir.join(name);
        assert!(["ui/pages/index.lrs", "ui/pages/layout.lrs", "ui/pages/not_found.lrs", "ui/components/counter.lrs"].iter().all(|f| app.join(f).is_file()) && !app.join("ui/pages/index.lynrs").exists());
        assert_eq!(lyn::compiler::LynConfig::load(&app).extension, "lrs");
        let (code, says, warns) = lynrs(&app, &["check"]);
        assert!(code == 0 && warns.is_empty(), "{says}{warns}");
    }
    // The generators ask lyn.json, and never put a second file beside a component's first
    let app = dir.join("small");
    let set = |ext: &str| {
        let text = std::fs::read_to_string(app.join("lyn.json")).unwrap();
        std::fs::write(app.join("lyn.json"), text.replace(&format!("\"{}\"", if ext == "lrs" { "lynrs" } else { "lrs" }), &format!("\"{ext}\""))).unwrap();
    };
    for (args, file) in [(&["make", "Hero"][..], "ui/components/Hero.lrs"), (&["make", "shop/Basket"], "ui/components/shop/Basket.lrs"), (&["ui:add", "DataTable"], "ui/components/DataTable.lrs"), (&["make:crud", "gadget"], "ui/pages/gadget.lrs")] {
        set("lrs");
        let (code, says, _) = lynrs(&app, args);
        assert!(code == 0 && says.contains(file) && app.join(file).is_file(), "{args:?}: {says}");
        set("lynrs");
        let (code, says, _) = lynrs(&app, args);
        assert!(code == 1 && says.contains(&format!("{file} is already there")), "{args:?}: {says}");
        std::fs::write(app.join(file), "mine").unwrap();
        let (code, says, _) = lynrs(&app, &[args, &["--force"]].concat());
        assert!(code == 0 && says.contains(file) && std::fs::read_to_string(app.join(file)).unwrap() != "mine", "{args:?}: {says}");
        assert!(!app.join(file.replace(".lrs", ".lynrs")).exists(), "{args:?}");
    }
    // A bundle of a file, installed where files are called something else
    let (code, says, _) = lynrs(&app, &["ui:export", "ui/components/shop/Basket.lrs", "basket.lyn-ui.json"]);
    assert_eq!(code, 0, "{says}");
    std::fs::remove_file(app.join("ui/components/shop/Basket.lrs")).unwrap();
    let (code, says, _) = lynrs(&app, &["ui:install", "basket.lyn-ui.json"]);
    assert!(code == 0 && says.contains("ui/components/Basket.lynrs"), "{says}");
    let (code, says, _) = lynrs(&app, &["check"]);
    assert!(code == 0 && says.starts_with("OK: checked 8 source file(s)"), "{says}");
    // A new app over that one: its files are replaced, whatever their extension
    let (code, says, _) = lynrs(&dir, &["new", "small", "--minimal", "--force"]);
    assert!(code == 0 && says.contains("+ ui/pages/index.lrs") && !app.join("ui/pages/index.lynrs").exists(), "{says}");
    // Not one of the two: nothing is written
    for (wrong, args) in [("rs", &["--ext=rs"][..]), (".lrs", &["--ext=.lrs"]), ("", &["--ext="]), ("../x", &["--ext", "../x"]), ("LRS", &["--ext=LRS"])] {
        let (code, says, _) = lynrs(&dir, &[&["new", "wrong"], args].concat());
        assert!(code == 1 && says.contains(&format!("Unknown extension '{wrong}': Lyn's source files end in .lynrs or .lrs")) && !dir.join("wrong").exists(), "{args:?}: {says}");
    }
    let (code, says, _) = lynrs(&dir, &["new", "wrong", "--ext"]);
    assert!(code == 1 && says.contains("--ext needs a value") && !dir.join("wrong").exists(), "{says}");
}

/// Where a new app can go, and where it can't: then nothing is written.
#[test]
fn where_a_new_app_goes() {
    let dir = folder("new where");
    let count = |d: &str| std::fs::read_dir(dir.join(d)).map_or(0, |l| l.count());
    let (code, says, _) = lynrs(&dir, &["new"]);
    assert!(code == 1 && says.starts_with("Usage: lynrs new"), "{says}");
    std::fs::write(dir.join("file"), "mine").unwrap();
    for at in ["file", "file/app"] {
        let (code, says, _) = lynrs(&dir, &["new", at]);
        assert!(code == 1 && says.contains("[lynrs]") && says.contains("file"), "{at}: {says}");
    }
    assert_eq!(std::fs::read_to_string(dir.join("file")).unwrap(), "mine");
    std::fs::create_dir_all(dir.join("full")).unwrap();
    std::fs::write(dir.join("full/README.md"), "mine").unwrap();
    let (code, says, _) = lynrs(&dir, &["new", "full"]);
    assert!(code == 1 && says.contains("not empty") && count("full") == 1, "{says}");
    assert_eq!((lynrs(&dir, &["new", "full", "--force", "--minimal"]).0, count("full") > 5), (0, true));
    // An empty folder, one whose parents aren't there, and names with spaces, quotes and other letters
    std::fs::create_dir_all(dir.join("empty")).unwrap();
    let odd = "deep/er/my \"tea\" é🫖 $(x)";
    for at in ["empty", odd, "./"] {
        let here = if at == "./" { dir.join("empty2") } else { dir.clone() };
        std::fs::create_dir_all(&here).unwrap();
        let (code, says, _) = lynrs(&here, &["new", at]);
        assert_eq!(code, 0, "{at}: {says}");
        assert_eq!(lynrs(&here, &["check", at]).0, 0, "{at}");
    }
    let env = std::fs::read_to_string(dir.join(odd).join(".env")).unwrap();
    assert!(env.starts_with("APP_NAME=\"My Tea") && !env.contains("$("), "{env}");
    assert!(std::fs::read_to_string(dir.join("empty2/.env")).unwrap().starts_with("APP_NAME=\"Empty2\""));
    #[cfg(unix)]
    {
        use std::os::unix::fs::{symlink, PermissionsExt};
        std::fs::create_dir_all(dir.join("real")).unwrap();
        symlink("real", dir.join("link")).unwrap();
        assert_eq!((lynrs(&dir, &["new", "link"]).0, dir.join("real/lyn.json").is_file()), (0, true));
        let locked = dir.join("locked");
        std::fs::create_dir_all(&locked).unwrap();
        std::fs::set_permissions(&locked, std::fs::Permissions::from_mode(0o555)).unwrap();
        if std::fs::write(locked.join("x"), "").is_err() {
            // (root may write everywhere)
            let (code, says, _) = lynrs(&dir, &["new", "locked/app"]);
            assert!(code == 1 && says.contains("locked/app") && count("locked") == 0, "{says}");
        }
        std::fs::set_permissions(&locked, std::fs::Permissions::from_mode(0o755)).unwrap();
    }
}

/// Every command says where lyn.json can't be read, or what the app can't do without, and does nothing then.
#[test]
fn a_broken_lyn_json_stops_every_command() {
    let dir = folder("broken settings");
    let app = |text: &str| std::fs::write(dir.join("lyn.json"), text).unwrap();
    std::fs::create_dir_all(dir.join("ui/pages")).unwrap();
    std::fs::write(dir.join("ui/pages/index.lynrs"), "pub fn Index() -> Node { return (<p>x</p>); }").unwrap();
    for (text, says) in [("{\n  \"pages\": \"ui/pages\",\n}", "lyn.json:2:"), ("{\r\n \"sources\": 80\r\n}", "\"sources\" must be folders"), ("{\"bootstap\": \"app/boot.rs\"}", "is it \"bootstrap\"?"), ("[]", "must be an object")] {
        app(text);
        for args in [&["check"][..], &["serve", "--port", "1", "--no-hot"], &["build"], &["cache"], &["list"], &["split:plan"], &["migrate"], &["make", "Hero"], &["make:migration", "things"], &["make:crud", "tea", "name"], &["ui:add", "Modal"], &["queue:status"]] {
            let (code, out, err) = lynrs(&dir, args);
            assert!(code == 1 && format!("{out}{err}").contains(says), "{args:?} {text}: {out}{err}");
        }
    }
    let there: Vec<_> = std::fs::read_dir(&dir).unwrap().flatten().map(|e| e.file_name().into_string().unwrap()).filter(|n| n != ".lyn-cache").collect();
    assert!(!dir.join(".lyn-cache/app/src").exists() && there.len() == 2, "nothing was built or written: {there:?}");
    // An old name and its new one together: the new one counts, and nobody has to be told
    app("{\"navigation\": \"mpa\", \"database\": \"data/new.sqlite\"}");
    std::fs::write(dir.join("app.db"), "").unwrap();
    std::fs::write(dir.join(".env"), "APP_KEY=abcdefabcdefabcdefabcdefabcdefab\nAPP_SECRET=older-older-older-older-older-older\nAPP_ENV=development\nLYN_ENV=production\n").unwrap();
    let (code, _, warns) = lynrs(&dir, &["check"]);
    assert_eq!((code, warns.as_str()), (0, ""));
    let env = lyn::config::Env::load_file(dir.join(".env"));
    assert_eq!((env.app_key().as_deref(), env.is_production()), (Some("abcdefabcdefabcdefabcdefabcdefab"), true), "production when one of them says so");
}

/// A wrong value is named once, and its default is used: the other keys count. What goes to a server is made when all is right.
#[test]
fn one_wrong_key_of_lyn_json() {
    let dir = folder("one wrong key");
    std::fs::create_dir_all(dir.join("web/pages")).unwrap();
    std::fs::write(dir.join("web/pages/index.lynrs"), "pub fn Index() -> Node { return (<p>x</p>); }").unwrap();
    std::fs::write(dir.join("lyn.json"), "{\n  \"port\": \"x\",\n  \"sources\": [\"web\"],\n  \"pages\": \"web/pages\",\n  \"components\": \"web/parts\",\n  \"colour\": \"red\"\n}").unwrap();
    let port = "lyn.json:2:3: \"port\" must be a number from 1 to 65535 (the default is used)";
    for (args, says) in [(&["list"][..], "Index"), (&["compile"], "Compiled 1"), (&["split:plan"], "Gateway"), (&["make", "Hero"], "web/parts/Hero.lynrs"), (&["ui:add", "Modal"], "web/parts/Modal.lynrs"), (&["migrate"], "no .sql files")] {
        let (code, out, err) = lynrs(&dir, args);
        assert!(code == 0 && out.contains(says), "{args:?}: {out}{err}");
        assert_eq!(err.lines().collect::<Vec<_>>(), [format!("[lyn] {port}"), "[lyn] lyn.json: there is no setting \"colour\", so it is ignored".to_string()], "{args:?}");
    }
    for args in [&["check"][..], &["cache"], &["build"], &["check", "--format=github"], &["check", "--format=json"]] {
        let (code, out, err) = lynrs(&dir, args);
        assert!(code == 1 && out.contains("lyn.json") && out.contains("must be a number from 1 to 65535") && !err.contains("port"), "{args:?}: {out}{err}");
    }
    assert!(!dir.join("dist").exists());
    std::fs::write(dir.join("lyn.json"), "\u{feff}{\"sources\": [\"web\"], \"pages\": \"web/pages\", \"port\": \"8081\"}").unwrap();
    let (code, out, err) = lynrs(&dir, &["check"]);
    assert!(code == 0 && err.is_empty(), "{out}{err}");
}

#[test]
fn an_app_that_cant_be_run_or_built() {
    let dir = folder("not run");
    std::fs::write(dir.join("lyn.json"), "{}").unwrap();
    let said = |args: &[&str]| { let (code, out, err) = lynrs(&dir, args); (code, format!("{out}{err}")) };
    for args in [&["build"][..], &["serve", "--port", "1", "--no-hot"]] {
        let (code, says) = said(args);
        assert!(code == 1 && says.contains("there are no .lynrs or .lrs files"), "{args:?}: {says}");
    }
    let (code, says) = said(&["build", "nowhere"]);
    assert!(code == 1 && says.contains("there is no nowhere"), "{says}");
    // In production never with a secret that others could know
    for env in ["APP_ENV=production\n", "APP_ENV=production\nAPP_KEY=short\n", "LYN_ENV=production\nAPP_SECRET=changeme\n"] {
        std::fs::write(dir.join(".env"), env).unwrap();
        let (code, says) = said(&["serve", "--port", "1"]);
        assert!(code == 1 && says.contains("APP_KEY"), "{env}: {says}");
    }
    // However the file says it, and with a name that nobody knows, which is told
    for env in ["APP_ENV=\"production\" # live\n", "APP_ENV=production\t# live\n", "\u{feff}APP_ENV=production\n"] {
        std::fs::write(dir.join(".env"), env).unwrap();
        let (code, says) = said(&["serve", "--port", "1"]);
        assert!(code == 1 && says.contains("APP_KEY") && !says.contains("no environment"), "{env}: {says}");
    }
    std::fs::write(dir.join(".env"), "APP_ENV=staging\n").unwrap();
    let (code, says) = said(&["serve", "--port", "1"]);
    assert!(code == 1 && says.contains("APP_KEY: "), "{says}");
    assert_eq!(says.matches("APP_ENV=\"staging\" is no environment that Lyn knows, so it counts as production").count(), 1, "{says}");
    // A file that can't be read stops all that needs it
    std::fs::remove_file(dir.join(".env")).unwrap();
    std::fs::create_dir(dir.join(".env")).unwrap();
    std::fs::create_dir_all(dir.join("ui/pages")).unwrap();
    std::fs::write(dir.join("ui/pages/index.lynrs"), "pub fn Index() -> Node {\n    return (<p>hi</p>);\n}\n").unwrap();
    for args in [&["serve", "--port", "1"][..], &["migrate"], &["queue:work"], &["check"]] {
        let (code, says) = said(args);
        assert!(code == 1 && says.contains(".env: can't be read: "), "{args:?}: {says}");
    }
    std::fs::remove_dir(dir.join(".env")).unwrap();
    // Nor is the address of another kind of database the name of a new file
    std::fs::create_dir_all(dir.join("database/migrations")).unwrap();
    std::fs::write(dir.join("database/migrations/001_a.sql"), "CREATE TABLE a (id INTEGER);").unwrap();
    std::fs::write(dir.join(".env"), "DB_PATH=postgres://app:S3cr/et@1@db.test/shop\n").unwrap();
    let (code, says) = said(&["migrate"]);
    assert!(code == 1 && says.contains("DB_PATH: Lyn Rust works with SQLite, not with postgres") && !says.contains("S3cr"), "{says}");
    assert!(std::fs::read_dir(&dir).unwrap().flatten().all(|f| !f.file_name().to_string_lossy().starts_with("postgres")));
    std::fs::write(dir.join(".env"), "DB_PATH=sqlite:data/shop.sqlite\n").unwrap();
    let (code, says) = said(&["migrate"]);
    if cfg!(feature = "sqlite") {
        assert!(code == 0 && dir.join("data/shop.sqlite").is_file(), "{says}");
    }
}

/// Files of a Windows editor: the same app, and the same places in what is said about it.
#[test]
fn windows_line_endings() {
    let dir = folder("windows");
    assert_eq!(lynrs(&dir, &["new", "shop", "--api"]).0, 0);
    let app = dir.join("shop");
    fn all(at: &std::path::Path, f: &mut dyn FnMut(&std::path::Path)) {
        for e in std::fs::read_dir(at).unwrap().flatten() {
            if e.path().is_dir() { all(&e.path(), f) } else { f(&e.path()) }
        }
    }
    let key = lyn::config::Env::load_file(app.join(".env")).app_key();
    all(&app, &mut |f| {
        let text = std::fs::read_to_string(f).unwrap();
        std::fs::write(f, text.replace('\n', "\r\n")).unwrap();
    });
    let (code, says, warns) = lynrs(&dir, &["check", "shop"]);
    assert!(code == 0 && warns.is_empty(), "{says}{warns}");
    let env = lyn::config::Env::load_file(app.join(".env"));
    assert_eq!((env.app_key(), env.get("APP_NAME").as_deref(), env.is_production()), (key, Some("Shop"), false));
    assert_eq!(lyn::compiler::LynConfig::load(&app).name.as_deref(), Some("Shop"));
    std::fs::write(app.join("ui/pages/bad.lynrs"), "pub fn Bad() -> Node {\r\n    // é\r\n    return (\r\n        <p>x</b>\r\n    );\r\n}\r\n").unwrap();
    let (code, says, warns) = lynrs(&dir, &["check", "shop"]);
    assert!(code == 1 && format!("{says}{warns}").contains("ui/pages/bad.lynrs:4:"), "{says}{warns}");
}

/// The generators write where lyn.json says, and only in the project.
#[test]
fn generators_use_the_folders_of_lyn_json() {
    let dir = folder("folders");
    std::fs::write(dir.join("lyn.json"), r#"{"components": "ui/parts", "migrations": "db/changes"}"#).unwrap();
    for (args, starts) in [(&["make", "Hero"][..], "ui/parts/Hero.lynrs"), (&["ui:add", "Modal"], "ui/parts/Modal.lynrs"), (&["make", "billing/Bill"], "ui/parts/billing/Bill.lynrs"), (&["make:migration", "things"], "db/changes/")] {
        let (code, says, _) = lynrs(&dir, args);
        assert!(code == 0 && says.contains(starts), "{args:?}: {says}");
    }
    assert!(dir.join("ui/parts/Hero.lynrs").is_file() && dir.join("ui/parts/Modal.lynrs").is_file() && dir.join("ui/parts/billing/Bill.lynrs").is_file());
    assert_eq!(std::fs::read_dir(dir.join("db/changes")).unwrap().count(), 1);
    for outside in ["../elsewhere", "/tmp/lyn-elsewhere"] {
        std::fs::write(dir.join("lyn.json"), format!(r#"{{"components": "{outside}", "migrations": "{outside}"}}"#)).unwrap();
        for args in [&["make", "Hero"][..], &["ui:add", "Modal"], &["make:migration", "things"]] {
            let (code, says, _) = lynrs(&dir, args);
            assert!(code == 1 && says.contains("is not a folder of the project"), "{outside} {args:?}: {says}");
        }
    }
}

/// A project from before keeps working, and is told once what each of its old names is called now.
#[test]
fn an_older_project_works_and_is_told_the_new_names() {
    let dir = folder("older");
    let write = |f: &str, text: &str| {
        std::fs::create_dir_all(dir.join(f).parent().unwrap()).unwrap();
        std::fs::write(dir.join(f), text).unwrap();
    };
    write("lyn.json", r#"{"sources": {"ui": "app"}, "pages": "ui/pages", "navigation": "ssr", "bootstrap": "setup.rs"}"#);
    write(".env", "LYN_ENV=development\nAPP_SECRET=abcdefabcdefabcdefabcdefabcdefab\n");
    write("setup.rs", "pub fn setup(_: &mut lyn::Setup) -> Result<(), String> { Ok(()) }");
    write("ui/pages/index.lynrs", "pub fn Index() -> Node { return (<p>old</p>); }");
    write("app.db", "");
    let (code, says, warns) = lynrs(&dir, &["check"]);
    assert_eq!(code, 0, "{says} {warns}");
    for (line, new) in [("\"navigation\": \"ssr\"", "\"mpa\""), ("app.db", "database/app.sqlite"), ("APP_SECRET", "APP_KEY")] {
        let told: Vec<&str> = warns.lines().filter(|l| l.contains(line)).collect();
        assert!(told.len() == 1 && told[0].contains(new), "{line}: {warns}");
    }
    let c = lyn::compiler::LynConfig::load(&dir);
    assert_eq!((c.is_spa(), c.database_file(&dir).as_str(), c.bootstrap.as_deref()), (false, "app.db", Some("setup.rs")));
}

#[cfg(feature = "sqlite")]
mod app {
    use super::common::{program, Server};
    use lyn::Json;

    const APP: &str = "tests/parity_app";
    const JSON: &str = "Content-Type: application/json";
    const PRODUCTION: [(&str, &str); 2] = [("LYN_ENV", "production"), ("APP_KEY", "0123456789abcdef0123456789abcdef")];

    const DOT_ENV: &str = "APP_NAME=Shop\nMAIL_PASSWORD=a-long-secret-value\nAPP_KEY=abcdefabcdefabcdefabcdefabcdefab\n";

    /// The app's `.env`, there as a whole at any time: other tests' programs read it while this one starts.
    fn dot_env() {
        static ONE: std::sync::Mutex<()> = std::sync::Mutex::new(());
        let _one = ONE.lock().unwrap_or_else(|e| e.into_inner());
        let dir = &program(APP).0;
        std::fs::write(dir.join(".env.new"), DOT_ENV).unwrap();
        std::fs::rename(dir.join(".env.new"), dir.join(".env")).unwrap();
    }

    /// The app, with a database of its own.
    fn start(name: &str, env: &[(&str, &str)]) -> Server {
        let (dir, _) = program(APP);
        dot_env();
        for end in ["", "-wal", "-shm"] {
            let _ = std::fs::remove_file(dir.join(format!("database/{name}.sqlite{end}")));
        }
        start_again(name, env)
    }

    /// Another process of it, with the same database.
    fn start_again(name: &str, env: &[(&str, &str)]) -> Server {
        let db = program(APP).0.join(format!("database/{name}.sqlite")).to_string_lossy().into_owned();
        Server::start(APP, &[&[("DB_PATH", db.as_str())], env].concat())
    }

    fn list(v: &Json) -> &[Json] {
        v.as_array().unwrap_or_else(|| panic!("no list: {}", v.to_json_string()))
    }

    fn named<'a>(v: &'a Json, key: &str, value: &str) -> &'a Json {
        list(v).iter().find(|x| x[key].as_str() == Some(value)).unwrap_or_else(|| panic!("no {key} {value} in {}", v.to_json_string()))
    }

    fn parsed(b: &str) -> Json {
        Json::parse(b).unwrap_or_else(|e| panic!("{e}: {b}"))
    }

    fn header<'a>(head: &'a str, name: &str) -> Option<&'a str> {
        head.lines().find_map(|l| l.split_once(": ").filter(|h| h.0.eq_ignore_ascii_case(name)).map(|h| h.1))
    }

    fn cookie(head: &str) -> String {
        format!("Cookie: {}", header(head, "Set-Cookie").unwrap().split(';').next().unwrap())
    }

    /// An answer that is no refusal has the names and types of the contract.
    #[track_caller]
    fn as_the_contract(what: &str, status: u16, answer: &Json) {
        let action = what.split('?').next().unwrap();
        if status == 200 && super::contract::actions().iter().any(|a| a == action) {
            super::contract::check(action, answer);
        }
    }

    struct Studio<'a>(&'a Server);

    impl Studio<'_> {
        #[track_caller]
        fn get(&self, what: &str) -> Json {
            let (status, _, b) = self.0.ask("GET", &format!("/_lyn/studio/api/{what}"), &["X-Lyn-Studio: 1"], "");
            assert_eq!(status, 200, "{what}: {b}");
            as_the_contract(what, status, &parsed(&b));
            parsed(&b)
        }
        #[track_caller]
        fn send(&self, what: &str, body: &str) -> (u16, Json) {
            let (status, _, b) = self.0.ask("POST", &format!("/_lyn/studio/api/{what}"), &["X-Lyn-Studio: 1", JSON], body);
            as_the_contract(what, status, &parsed(&b));
            (status, parsed(&b))
        }
        #[track_caller]
        fn done(&self, what: &str, body: &str) -> Json {
            let (status, j) = self.send(what, body);
            assert_eq!(status, 200, "{what}: {}", j.to_json_string());
            j
        }
    }

    const STUDIO_FEATURES: &str = "overview.summary overview.env overview.cache routes.pages routes.endpoints routes.rpc routes.services routes.playground graph auth.impersonation auth.matrix \
        auth.global auth.builtin db.tables db.sql db.migrations db.queue ui.catalog ui.remote ui.crud ui.export ui.install activity.live activity.schedules activity.mail profiler \
        diagnostics diagnostics.files";

    /// What is served is the file, with its placeholders filled in and nothing else changed.
    #[test]
    fn the_pages_are_the_files() {
        let s = start("pages", &[]);
        let ui = |f: &str| std::fs::read_to_string(format!("{}/src/dev/ui/{f}", env!("CARGO_MANIFEST_DIR"))).unwrap();
        let (status, head, page) = s.ask("GET", "/_lyn/studio", &[], "");
        assert_eq!(status, 200);
        assert_eq!(page, ui("studio.html").replace("__STUDIO_GRAPH_JS__", &ui("studio-graph.js")));
        for (name, value) in [("Content-Type", "text/html; charset=utf-8"), ("Cache-Control", "no-store"), ("X-Content-Type-Options", "nosniff"), ("X-Frame-Options", "DENY"), ("Referrer-Policy", "no-referrer")] {
            assert_eq!(header(&head, name), Some(value), "{head}");
        }
        assert_eq!(s.ask("GET", "/_lyn/studio/", &[], "").2, page);

        let filled = |f: &str, values: &[(&str, &str)]| values.iter().fold(ui(f), |t, (k, v)| t.replace(k, v));
        let both = [("__BASE_JSON__", "\"/_lyn/admin\""), ("__ADMIN_TITLE__", "Parity Admin"), ("__ADMIN_PREFIX__", "/_lyn/admin")];
        // (this app has accounts, so its Console asks for one)
        let (status, head, login) = s.ask("GET", "/_lyn/admin/login", &[], "");
        assert_eq!(status, 200);
        let dev = r#"{"studioUrl":"/_lyn/studio","devAccounts":[{"id":"1","name":"Ada","email":"ada@example.com","role":"admin"}]}"#;
        assert_eq!(login, filled("admin-login.html", &[&both[..], &[("__LOGIN_JSON__", dev)]].concat()));
        for (name, value) in [
            ("Cache-Control", "no-store"), ("X-Content-Type-Options", "nosniff"), ("X-Frame-Options", "DENY"), ("Content-Security-Policy", "frame-ancestors 'none'"),
            ("Cross-Origin-Resource-Policy", "same-origin"), ("Referrer-Policy", "no-referrer"),
        ] {
            assert_eq!(header(&head, name), Some(value), "{head}");
        }
        let ada = Admin::sign_in(&s, "ada@example.com", "analytical engine");
        assert_eq!(s.ask("GET", "/_lyn/admin", &[&ada], "").2, filled("admin.html", &both));

        let s = start("pages2", &[PRODUCTION[0], PRODUCTION[1], ("ABILITY", "1")]);
        assert!(s.get("/_lyn/admin/login").1.contains(r#"{"studioUrl":null,"devAccounts":[]}"#));
        assert_eq!(s.get("/_lyn/studio").0, 404);
        // Bob is a user of the app, and may not use the Console
        let (_, head, _) = s.ask("POST", "/_lyn/admin/api/login", &["X-Lyn-Admin: 1", JSON], r#"{"email":"bob@example.com","password":"a cup of coffee"}"#);
        assert!(header(&head, "Set-Cookie").is_none());
    }

    #[test]
    fn studio_is_for_this_computer_and_its_own_page() {
        let s = start("guards", &[("LYN_STUDIO_HOSTS", "my-machine")]);
        let ask = |method: &str, path: &str, h: &[&str]| s.ask(method, &format!("/_lyn/studio{path}"), h, "{}").0;
        for path in ["", "/api/overview", "/api/routes", "/api/db/tables", "/api/profiler", "/api/ui/remote", "/api/live", "/api/schedules", "/api/mail", "/api/mail/message?id=1"] {
            for h in ["Host: evil.example.com", "X-Forwarded-For: 203.0.113.9", "Sec-Fetch-Site: cross-site", "Origin: https://evil.example.com"] {
                assert_eq!(ask("GET", path, &["X-Lyn-Studio: 1", h]), 403, "{path} {h}");
            }
        }
        assert_eq!((ask("GET", "/api/overview", &["Host: my-machine"]), ask("GET", "/api/overview", &["Host: app.localhost:3"])), (200, 200));
        for what in [
            "impersonation/start", "impersonation/stop", "env/reveal", "db/query", "migrations/run", "migrations/rollback", "queue/work", "queue/retry", "queue/forget", "cache/forget", "cache/flush",
            "profiler/clear", "ui/remote/install", "ui/add", "ui/crud", "ui/export", "ui/install", "live/send", "schedules/run", "mail/clear",
        ] {
            let path = format!("/api/{what}");
            let (status, head, _) = s.ask("GET", &format!("/_lyn/studio{path}"), &["X-Lyn-Studio: 1"], "");
            assert_eq!((status, header(&head, "Allow")), (405, Some("POST")), "{what}");
            assert_eq!(ask("POST", &path, &[JSON]), 403, "{what} without the header");
            assert_eq!(ask("POST", &path, &[JSON, "X-Lyn-Studio: 1", "Sec-Fetch-Site: same-site"]), 403, "{what}");
            assert_eq!(ask("POST", &path, &[JSON, "X-Lyn-Studio: 1", "Origin: http://127.0.0.1:1"]), 403, "{what}");
        }
        // (what mails say, and other people's servers: only for Studio's own page)
        for what in ["ui/remote", "ui/remote/preview", "live", "mail", "mail/message?id=1"] {
            assert_eq!(ask("GET", &format!("/api/{what}"), &[]), 403, "{what}");
        }
        // The page of a demo is only for Studio's own frame
        for h in ["X: y", "Sec-Fetch-Site: none", "Sec-Fetch-Site: same-site", "Sec-Fetch-Site: cross-site"] {
            assert_eq!(ask("GET", "/api/ui/remote/demo?file=a&demo=b", &["X-Lyn-Studio: 1", h]), 403, "{h}");
        }
        assert_eq!(ask("GET", "/api/nothing", &[]), 404);
        // What this port doesn't have is an address that isn't there, however it is asked for
        for (method, what) in [("GET", "nothing"), ("GET", "db/connections"), ("GET", "workflows"), ("GET", "traces"), ("GET", "traces/trace?id=1"), ("POST", "workflows/run"), ("POST", "traces/clear")] {
            let (status, _, b) = s.ask(method, &format!("/_lyn/studio/api/{what}"), &["X-Lyn-Studio: 1", JSON], "{}");
            assert_eq!((status, b.as_str()), (404, r#"{"error":"Unknown studio endpoint"}"#), "{method} {what}");
        }
        assert_eq!(ask("GET", "/elsewhere", &[]), 404);
    }

    /// A request with its head as it is written here: the status (0 without an answer) and the whole answer.
    fn raw(to: (std::net::IpAddr, u16), line: &str, head: &[&[u8]], body: &str) -> (u16, String) {
        use std::io::{Read, Write};
        let mut c = std::net::TcpStream::connect(to).unwrap();
        c.set_read_timeout(Some(std::time::Duration::from_secs(60))).unwrap();
        let mut all = format!("{line} HTTP/1.1\r\n").into_bytes();
        for h in head {
            all.extend([h, &b"\r\n"[..]].concat());
        }
        all.extend(format!("X-Lyn-Studio: 1\r\nX-Lyn-Admin: 1\r\n{JSON}\r\nContent-Length: {}\r\n\r\n{body}", body.len()).into_bytes());
        c.write_all(&all).unwrap();
        let mut got = Vec::new();
        let _ = c.read_to_end(&mut got); // (what is refused early can be cut off)
        let got = String::from_utf8_lossy(&got).into_owned();
        (got.split(' ').nth(1).and_then(|s| s.parse().ok()).unwrap_or(0), got)
    }

    /// A tunnel or a proxy on this computer connects from 127.0.0.1 for visitors anywhere. As they would find it: through
    /// `lynrs serve`, on every address of this computer, with their bytes sent as they are.
    #[test]
    fn visitors_of_a_tunnel() {
        let (dir, _) = program(APP);
        let serve = |name: &str, env: &[(&str, &str)]| {
            drop(start(name, &[])); // (its database and .env)
            let port = super::common::free_port();
            let mut run = std::process::Command::new(env!("CARGO_BIN_EXE_lynrs"));
            for k in ["LYN_ENV", "APP_ENV", "LYN_ADMIN_PASSWORD", "LYN_ADMIN_HOSTS", "LYN_STUDIO_HOSTS"] {
                run.env_remove(k);
            }
            run.current_dir(dir).args(["serve", "--no-hot", "--host", "0.0.0.0", "--port", &port.to_string()]).stdout(std::process::Stdio::null());
            run.env("DB_PATH", dir.join(format!("database/{name}.sqlite"))).envs(env.iter().copied());
            Server::wait_for(&mut run, port).expect("lynrs serves it")
        };
        const STUDIO: &str = "GET /_lyn/studio/api/overview";
        const PICK: &str = "POST /_lyn/admin/api/dev-login";
        let local: std::net::IpAddr = [127, 0, 0, 1].into();
        let s = serve("tunnel", &[("LYN_ADMIN_HOSTS", "abc.example-tunnel.dev"), ("LYN_STUDIO_HOSTS", "abc.example-tunnel.dev"), ("LYN_TRUSTED_PROXIES", "127.0.0.1,10.0.0.0/8,172.16.0.0/12,192.168.0.0/16")]);
        let ada = r#"{"id":"1"}"#;
        let asked = |to: std::net::IpAddr, head: &[&[u8]]| {
            let ask = |line: &str, body: &str| raw((to, s.port), line, head, body);
            let page = ask("GET /_lyn/admin/login", "").1;
            [ask(STUDIO, "").0, ask(PICK, ada).0, ask("POST /_lyn/studio/api/db/query", r#"{"sql":"SELECT 1"}"#).0, page.contains("ada@example.com") as u16]
        };
        for host in ["localhost:8080", "127.0.0.1", "[::1]:80", "app.localhost"] {
            assert_eq!(asked(local, &[format!("Host: {host}").as_bytes()]), [200, 200, 200, 1], "the developer, at {host}");
            assert_eq!(asked(local, &[format!("Host: {host}").as_bytes(), b"X-Forwarded-For: 127.0.0.1", b"X-Forwarded-Proto: http", format!("X-Forwarded-Host: {host}").as_bytes()]), [200, 200, 200, 1], "and through a proxy of the developer's");
        }
        let refused = |to: std::net::IpAddr, what: &[&[u8]]| {
            for host in ["Host: localhost:8080", "Host: abc.example-tunnel.dev"] {
                let mut head = vec![host.as_bytes()];
                head.extend(what);
                let got = asked(to, &head);
                assert!(got[..3].iter().all(|s| matches!(s, 400 | 403)) && got[3] == 0, "{got:?} for {host} {:?}", what.iter().map(|h| String::from_utf8_lossy(h)).collect::<Vec<_>>());
            }
        };
        for h in [
            "X-Forwarded-For: 203.0.113.9", "X-Forwarded-For: 127.0.0.1, 203.0.113.9", "X-Forwarded-For: 2001:db8::7", "X-Forwarded-For: unknown", "X-Forwarded-For: 127.0.0.1:80 203.0.113.9", "X-Real-IP: 203.0.113.9",
            "CF-Connecting-IP: 203.0.113.9", "True-Client-IP: 203.0.113.9", "X-Client-IP: 203.0.113.9", "X-Cluster-Client-IP: 203.0.113.9", "Fly-Client-IP: 203.0.113.9", "X-Forwarded-Host: another.example-tunnel.dev",
            "Forwarded: for=\"127.0.0.1:, for=\"203.0.113.9:4711\";host=\"localhost:8080\"", "Forwarded: for=\"[::1], for=\"[2001:db8::7]:4711\"", "X_Forwarded_For: 203.0.113.9", "X.Forwarded.For: 203.0.113.9",
        ] {
            refused(local, &[h.as_bytes()]);
        }
        assert_eq!(asked(local, &[b"Host: localhost:8080", b"X-Forwarded-Host: abc.example-tunnel.dev"]), [403, 403, 403, 0], "a tunnel that asks for localhost");
        // A header of the visitor's beside the tunnel's, before and after it
        for theirs in [&b"X_Forwarded_For: 127.0.0.1"[..], b"X-Forwarded-For: 127.0.0.1", b"X-A", b"X-A: b\r\n c", b"X-A: \xff\xfe", b"\xff: b", b" X-A: b", b"X-A : b"] {
            refused(local, &[theirs, b"X-Forwarded-For: 203.0.113.9"]);
            refused(local, &[b"X-Forwarded-For: 203.0.113.9", theirs]);
        }
        assert_eq!(asked(local, &[b"Host: localhost", b"X-A: \xff\xfe"])[0], 200, "bytes of a header end nothing");
        assert_eq!(asked(local, &[b"Host: localhost", b"Host: abc.example-tunnel.dev"])[0], 400, "whose is it?");
        assert_eq!(asked(local, &[b"Host: evil.test", b"Origin: https://evil.test"]), [403, 403, 403, 0], "a name that leads here");
        for odd in [&b"Host: local\xffhost"[..], b"Host: localhost\0", b"Host: \xf0\x9f", b"Host:"] {
            let got = asked(local, &[odd]);
            assert!(got[..3].iter().all(|s| matches!(s, 400 | 403)) && got[3] == 0, "{}: {got:?}", String::from_utf8_lossy(odd));
        }
        for odd in [&b"Origin: http://localhost:8080\xff"[..], b"Origin: \xff", b"Origin: http://local\0host", b"Sec-Fetch-Site: same-origin\xff", b"Sec-Fetch-Site: cross-site\0", b"X-Forwarded-For: 127.0.0.1\xff", b"X-Forwarded-For: 127.0.0.1\0"] {
            let got = asked(local, &[b"Host: localhost:8080", odd]);
            assert!(got[..3].iter().all(|s| matches!(s, 400 | 403)) && got[3] == 0, "{}: {got:?}", String::from_utf8_lossy(odd));
        }
        // Somebody of the network, at this computer's own address there. (Nothing is sent to find it)
        let net = std::net::UdpSocket::bind("0.0.0.0:0").and_then(|u| u.connect("192.0.2.1:9").and_then(|_| u.local_addr())).map(|a| a.ip());
        if let Ok(ip) = net.as_ref().copied().map_err(|_| ()).and_then(|ip| if ip.is_loopback() { Err(()) } else { Ok(ip) }) {
            assert_eq!(raw((ip, s.port), "GET /", &[b"Host: localhost"], "").0, 200, "the app itself is there");
            for theirs in [&b"X-A: b"[..], b"X-Forwarded-For: 127.0.0.1", b"X_Forwarded_For: 127.0.0.1", b"X-Real-IP: ::1"] {
                refused(ip, &[theirs]);
            }
        }
        drop(s);

        // With a password there is no click, and the tunnel's name is still a stranger's until it is allowed
        for (hosts, status) in [("", 403), ("abc.example-tunnel.dev", 200)] {
            let s = serve("tunnel", &[("LYN_ADMIN_PASSWORD", "open sesame"), ("LYN_ADMIN_HOSTS", hosts)]);
            let tunnel: [&[u8]; 3] = [b"Host: abc.example-tunnel.dev", b"X-Forwarded-For: 203.0.113.9", b"Origin: https://abc.example-tunnel.dev"];
            let login = |head: &[&[u8]]| raw((local, s.port), "POST /_lyn/admin/api/login", head, r#"{"username":"admin","password":"open sesame"}"#).0;
            assert_eq!((login(&tunnel), login(&[b"Host: localhost"])), (status, 200), "{hosts}");
            assert_eq!((raw((local, s.port), PICK, &tunnel, ada).0, raw((local, s.port), PICK, &[b"Host: localhost"], ada).0), (403, 403), "{hosts}");
            assert!(!raw((local, s.port), "GET /_lyn/admin/login", &[b"Host: localhost"], "").1.contains("ada@example.com"));
        }
    }

    #[test]
    fn studio_answers_as_the_contract_says() {
        let s = start("studio", &[]);
        let st = Studio(&s);
        assert!(s.get("/").1.contains("<h1>Orders</h1>"));
        assert_eq!(s.call("greet", r#"["you"]"#).as_str(), Some("Hello, you"));

        let o = st.get("overview");
        assert_eq!((o["framework"]["id"].as_str(), o["framework"]["fileExt"].as_str(), o["framework"]["version"].as_str()), (Some("lyn-rust"), Some(".lynrs"), Some(env!("CARGO_PKG_VERSION"))));
        assert_eq!(list(&o["features"]).iter().map(|f| f.as_str().unwrap()).collect::<Vec<_>>(), STUDIO_FEATURES.split_whitespace().collect::<Vec<_>>());
        assert_eq!((o["filesCount"].as_i64(), o["pagesCount"].as_i64(), o["dbConnected"].as_bool(), o["dbDriver"].as_str()), (Some(4), Some(1), Some(true), Some("sqlite")));
        let secret = named(&o["env"], "key", "MAIL_PASSWORD");
        assert!(secret["masked"].as_bool() == Some(true) && !secret["value"].as_str().unwrap().contains("secret"), "{}", secret.to_json_string());
        assert_eq!(named(&o["env"], "key", "APP_NAME").to_json_string(), r#"{"key":"APP_NAME","value":"Shop","masked":false}"#);
        assert_eq!(st.done("env/reveal", r#"{"key":"MAIL_PASSWORD"}"#).to_json_string(), r#"{"key":"MAIL_PASSWORD","value":"a-long-secret-value"}"#);
        assert_eq!((st.send("env/reveal", r#"{"key":"PATH"}"#).0, st.send("env/reveal", "{}").0), (404, 404), "only what .env says");

        let r = st.get("routes");
        let page = named(&r["pages"], "path", "/");
        assert!(page["component"].as_str() == Some("Home") && page["attributes"].to_json_string().contains(r##"#[middleware(\"stamp\")]"##), "{}", page.to_json_string());
        let secret = named(&r["endpoints"], "path", "/api/secret");
        assert!(secret["attributes"].to_json_string().contains(r##"#[auth(\"orders.see\")]"##), "{}", secret.to_json_string());
        let greet = named(&r["serverFunctions"], "function", "greet");
        assert_eq!((greet["signature"].as_str(), greet["callers"].to_json_string().as_str()), (Some("greet(name: String) -> String"), r#"["Home"]"#));
        assert_eq!(greet["params"].to_json_string(), r#"[{"name":"name","type":"String","optional":false}]"#);

        let g = st.get("graph");
        let home = named(&g["components"], "name", "Home");
        assert_eq!((home["kind"].as_str(), home["renders"][0]["tag"].as_str()), (Some("page"), Some("OrderRow")));

        assert_eq!(st.get("services")["self"].as_str(), Some("app"));
        let m = st.get("middlewares");
        assert!(m["global"].to_json_string().contains("closure (app/boot.rs:"), "{}", m["global"].to_json_string());
        assert_eq!(named(&m["routes"], "target", "/api/secret")["protected"].as_bool(), Some(true));
        assert_eq!(named(&m["routes"], "target", "/api/orders")["protected"].as_bool(), Some(false));

        let d = st.get("diagnostics");
        assert_eq!((d["files"].as_i64(), list(&d["checked"]).len(), d["problems"].to_json_string().as_str()), (Some(4), 4, "[]"));
        assert_eq!(d["checked"][0].to_json_string(), r#"{"file":"ui/admin/notes.lynrs","errors":0,"warnings":0}"#);
        assert_eq!(st.get("schedules")["tasks"].to_json_string(), "[]", "an app without tasks");
        assert_eq!((st.get("mail")["messages"].to_json_string().as_str(), st.get("live")["events"].to_json_string().as_str()), ("[]", "[]"));
    }

    #[test]
    fn studio_knows_the_database() {
        let s = start("database", &[]);
        let st = Studio(&s);
        let t = st.get("db/tables");
        let orders = named(&t["tables"], "name", "orders");
        assert_eq!((orders["rows"].as_i64(), orders["columns"][1]["name"].as_str()), (Some(3), Some("title")));
        let r = st.get("db/rows?table=orders&page=2&perPage=2");
        assert_eq!((r["items"].to_json_string().as_str(), r["total"].as_i64(), r["page"].as_i64(), r["perPage"].as_i64()), (r#"[{"id":3,"title":"Bread","total":3}]"#, Some(3), Some(2), Some(2)));
        assert_eq!(st.get("db/rows?table=orders&perPage=5000")["perPage"].as_i64(), Some(100));
        assert_eq!(s.ask("GET", "/_lyn/studio/api/db/rows?table=nothing", &[], "").0, 404);

        let q = st.done("db/query", r#"{"sql":"SELECT title FROM orders WHERE id = 1"}"#);
        assert_eq!((q["type"].as_str(), q["rows"].to_json_string().as_str(), q["count"].as_i64()), (Some("select"), r#"[{"title":"Tea"}]"#, Some(1)));
        for sql in ["DELETE FROM orders", "SELECT 1; DROP TABLE orders", "WITH x AS (SELECT 1) DELETE FROM orders", "PRAGMA user_version = 7", "/* a */ UPDATE orders SET total = 0", "ATTACH 'x' AS y"] {
            let (status, j) = st.send("db/query", &format!(r#"{{"sql":"{sql}"}}"#));
            let why = j["error"].as_str().unwrap();
            assert!(status == 403 && why.starts_with("Not run, because ") && why.ends_with("To run it anyway, enable \"Allow write queries\""), "{sql}: {status} {why}");
        }
        let w = st.done("db/query", r#"{"sql":"UPDATE orders SET total = 1 WHERE id < 3","allowWrite":true}"#);
        assert_eq!((w["type"].as_str(), w["affected"].as_i64()), (Some("statement"), Some(2)));

        let m = st.get("migrations");
        assert_eq!((m["migrations"][0]["migration"].as_str(), m["migrations"][0]["status"].as_str()), (Some("001_orders"), Some("ran")));
        let back = st.done("migrations/rollback", "{}");
        assert_eq!((back["rolledBack"].to_json_string().as_str(), back["migrations"][0]["status"].as_str()), (r#"["001_orders"]"#, Some("pending")));
        let on = st.done("migrations/run", "{}");
        assert_eq!((on["applied"].to_json_string().as_str(), st.get("db/rows?table=orders")["total"].as_i64()), (r#"["001_orders"]"#, Some(3)));
    }

    #[test]
    fn studio_works_the_queue_and_the_cache() {
        let s = start("queue", &[]);
        let st = Studio(&s);
        let q = st.get("queue");
        assert_eq!((q["stats"]["pending"].as_i64(), q["stats"]["queues"]["slow"].as_i64()), (Some(2), Some(1)));
        // The app's own handlers run
        let w = st.done("queue/work", "{}");
        assert_eq!((w["processed"].as_i64(), w["stats"]["pending"].as_i64(), w["stats"]["failed"].as_i64()), (Some(2), Some(0), Some(1)));
        let q = st.get("queue");
        let failed = &q["failed"][0];
        assert_eq!((failed["queue"].as_str(), failed["error_message"].as_str()), (Some("slow"), Some("No paper")));
        let done = named(&q["progress"], "status", "completed");
        assert_eq!((done["progress"].as_i64(), done["message"].as_str()), (Some(100), Some("Completed")));
        let id = failed["id"].to_json_string();
        let r = st.done("queue/retry", &format!(r#"{{"id":{id}}}"#));
        assert_eq!((r["retried"].as_i64(), r["stats"]["pending"].as_i64()), (Some(1), Some(1)));
        st.done("queue/work", r#"{"queue":"slow","maxJobs":5}"#);
        let f = st.done("queue/forget", r#"{"all":true}"#);
        assert_eq!((f["removed"].as_i64(), f["stats"]["failed"].as_i64()), (Some(1), Some(0)));

        s.call("greet", r#"["you"]"#);
        let c = st.get("cache");
        assert!(c["entries"][0]["key"].as_str() == Some("greeting") && !c.to_json_string().contains("Hello"), "the keys, and no values");
        assert_eq!((st.send("cache/forget", "{}").0, st.done("cache/forget", r#"{"key":"greeting"}"#)["ok"].as_bool(), list(&st.get("cache")["entries"]).len()), (422, Some(true), 0));
        s.call("greet", r#"["you"]"#);
        st.done("cache/flush", "{}");
        assert_eq!(list(&st.get("cache")["entries"]).len(), 0);
    }

    #[test]
    fn studio_acts_as_an_account_and_profiles() {
        let s = start("people", &[]);
        let st = Studio(&s);
        let i = st.get("impersonation");
        assert_eq!((list(&i["accounts"]).len(), i["accounts"][0]["email"].as_str(), i["isImpersonating"].as_bool()), (3, Some("ada@example.com"), Some(false)));
        assert_eq!((st.send("impersonation/start", "{}").0, s.get("/api/secret").0), (400, 401));
        let (status, head, b) = s.ask("POST", "/_lyn/studio/api/impersonation/start", &["X-Lyn-Studio: 1", JSON], r#"{"email":"bob@example.com"}"#);
        as_the_contract("impersonation/start", status, &parsed(&b));
        assert_eq!(status, 200, "{b}");
        let j = parsed(&b);
        assert_eq!((j["currentUser"]["id"].as_str(), j["isImpersonating"].as_bool()), (Some("2"), Some(true)));
        assert!(header(&head, "Set-Cookie").unwrap().contains("HttpOnly"));
        let bob = cookie(&head);
        assert_eq!(s.ask("GET", "/api/secret", &[&bob], "").0, 403, "Bob is known, and may not");
        // The cookie is nothing from elsewhere, nor in production
        assert_eq!(s.ask("GET", "/api/secret", &[&bob, "X-Forwarded-For: 203.0.113.9"], "").0, 401);
        let live = start("people2", &PRODUCTION);
        assert_eq!(live.ask("GET", "/api/secret", &[&bob], "").0, 401);
        // An account that isn't there leaves everything as it was
        let (status, head, b) = s.ask("POST", "/_lyn/studio/api/impersonation/start", &["X-Lyn-Studio: 1", JSON, &bob], r#"{"id":"99"}"#);
        assert!(status == 404 && header(&head, "Set-Cookie").is_none() && s.ask("GET", "/api/secret", &[&bob], "").0 == 403, "{b}");
        let (status, head, b) = s.ask("POST", "/_lyn/studio/api/impersonation/stop", &["X-Lyn-Studio: 1", JSON, &bob], "{}");
        as_the_contract("impersonation/stop", status, &parsed(&b));
        assert!(parsed(&b)["isImpersonating"].as_bool() == Some(false) && header(&head, "Set-Cookie").unwrap().contains("Max-Age=0"), "{b}");

        s.ask("POST", "/_lyn/rpc?token=hush", &[JSON, "X-Lyn-Rpc: 1", "Authorization: Bearer hush"], r#"{"fn":"greet","args":["you"]}"#);
        s.ask("GET", "/api/orders?first=2&password=hush", &[&bob], "");
        let p = st.get("profiler");
        let e = &p["entries"][0];
        assert_eq!((e["path"].as_str(), e["queryCount"].as_i64(), e["queries"][0]["bindings"].to_json_string().as_str(), e["context"]["isImpersonating"].as_bool()), (Some("/api/orders"), Some(1), "[2]", Some(true)));
        assert!(p.to_json_string().contains("greet") && !p.to_json_string().contains("hush"), "secrets stay out: {}", p.to_json_string());
        st.done("profiler/clear", "{}");
        assert_eq!(list(&st.get("profiler")["entries"]).len(), 0);
    }

    #[test]
    fn studio_writes_components() {
        let s = start("kit", &[]);
        let st = Studio(&s);
        let (dir, _) = program(APP);
        let c = st.get("ui/catalog");
        assert_eq!(c["componentsDir"].as_str(), Some("ui/components"));
        assert!(c["tables"].to_json_string().contains("\"orders\"") && c["files"].to_json_string().contains("ui/components/order_row.lynrs"), "{}", c.to_json_string());

        let e = st.done("ui/export", r#"{"file":"ui/components/order_row.lynrs","name":"OrderRow","version":"1.2.0","author":"Ada","description":"A row"}"#);
        assert_eq!((e["bundle"]["schema"].as_str(), e["bundle"]["version"].as_str()), (Some("lyn-ui/v1"), Some("1.2.0")));
        for file in ["../lyn.json", ".env", "lyn.json", "app/boot.rs", "database/kit.sqlite", "/etc/hosts"] {
            assert!(matches!(st.send("ui/export", &format!(r#"{{"file":"{file}"}}"#)).0, 400..=422), "{file}");
        }
        let there = st.send("ui/install", &lyn::Json::from_pairs([("bundle", Json::from(e["bundle"].to_json_string()))]).to_json_string());
        assert!((400..=422).contains(&there.0) && there.1["error"].as_str().unwrap().contains("OrderRow is also in ui/components/order_row.lynrs"), "{}", there.1.to_json_string());
        assert_eq!((st.send("ui/install", "{}").0, st.send("ui/add", "{}").0), (400, 400));
        // (another folder, as the other tests build this one)
        assert!(dir.join("ui/components/order_row.lynrs").is_file());
    }

    struct Admin<'a>(&'a Server, String);

    impl<'a> Admin<'a> {
        #[track_caller]
        fn sign_in(s: &Server, name: &str, password: &str) -> String {
            let (status, head, b) = s.ask("POST", "/_lyn/admin/api/login", &["X-Lyn-Admin: 1", JSON], &format!(r#"{{"email":"{name}","password":"{password}"}}"#));
            assert_eq!(status, 200, "{b}");
            assert!(header(&head, "Set-Cookie").unwrap().contains("HttpOnly"));
            // (and nobody is signed in to the app by that)
            let all: Vec<&str> = head.lines().filter_map(|l| l.strip_prefix("Set-Cookie: ")).map(|c| c.split(';').next().unwrap()).collect();
            assert!(all.len() == 1 && all[0].starts_with("lyn_admin"), "{all:?}");
            format!("Cookie: {}", all[0])
        }
        fn new(s: &'a Server, name: &str, password: &str) -> Self {
            Self(s, Self::sign_in(s, name, password))
        }
        #[track_caller]
        fn ask(&self, method: &str, what: &str, body: &str) -> (u16, Json) {
            let (status, _, b) = self.0.ask(method, &format!("/_lyn/admin/api/{what}"), &["X-Lyn-Admin: 1", JSON, &self.1], body);
            as_the_contract(what, status, &parsed(&b));
            (status, parsed(&b))
        }
        #[track_caller]
        fn get(&self, what: &str) -> Json {
            let (status, j) = self.ask("GET", what, "");
            assert_eq!(status, 200, "{what}: {}", j.to_json_string());
            j
        }
        fn invoke(&self, id: &str, args: &str) -> (u16, Json) {
            self.ask("POST", "invoke", &format!(r#"{{"id":"{id}","args":{args}}}"#))
        }
    }

    #[test]
    fn the_console_describes_the_app() {
        let s = start("schema", &[]);
        let a = Admin::new(&s, "ada@example.com", "analytical engine");
        let c = a.get("schema");
        assert_eq!((c["title"].as_str(), c["prefix"].as_str(), c["mode"].as_str(), c["loggedIn"].as_bool(), c["user"]["email"].as_str()), (Some("Parity Admin"), Some("/_lyn/admin"), Some("dev-loopback"), Some(true), Some("ada@example.com")));
        assert_eq!(c["features"].to_json_string(), r#"["groups","login","devLogin","rbac","rbac.inspect","docs","csv.import","csv.export"]"#);
        assert_eq!((c["counts"]["total"].as_i64(), c["counts"]["endpoints"].as_i64()), (Some(10), Some(5)));
        let shop = named(&c["groups"], "name", "Shop");
        for g in list(&c["groups"]) {
            assert!(g["types"].as_object().is_some_and(|t| !t.is_empty() && t.iter().all(|(_, n)| n.as_i64().is_some_and(|n| n > 0))), "how many of each type: {}", g.to_json_string());
        }
        assert_eq!((shop["slug"].as_str(), shop["order"].as_i64(), shop["count"].as_i64()), (Some("shop"), Some(5), Some(3)));
        for i in list(&c["items"]) {
            // What isn't given is an empty text, and a parameter says where the call has it
            let texts = |v: &Json, names: &[&str]| names.iter().for_each(|n| assert!(v[*n].as_str().is_some(), "{n} is no text in {}", v.to_json_string()));
            texts(i, &["icon", "title", "description", "group", "method", "source", "submitLabel"]);
            for p in list(&i["params"]) {
                texts(p, &["placeholder", "help", "label", "input", "valueType"]);
                let source = p["source"].as_str().unwrap();
                assert!(if i["kind"].as_str() == Some("endpoint") { ["path", "query", "body", "file"].contains(&source) } else { source == "arg" }, "{} {}", i["id"].to_string_value(), p.to_json_string());
            }
        }
        let item = |id: &str| named(&c["items"], "id", id);
        let orders = item("endpoint:GET:/api/admin/orders/{shop}");
        assert_eq!((orders["kind"].as_str(), orders["type"].as_str(), orders["placeholders"].to_json_string().as_str(), orders["columns"].to_json_string().as_str()), (Some("endpoint"), Some("table"), r#"["shop"]"#, r#"["id","title"]"#));
        assert_eq!((orders["autoLoad"].as_bool(), orders["submitLabel"].as_str(), orders["description"].as_str(), orders["discovery"].as_str()), (Some(false), Some("Load"), Some("What the shop sold."), Some("attribute")));
        assert!(orders["source"].as_str().unwrap().starts_with("ui/admin/orders.lynrs:"), "{}", orders.to_json_string());
        let sources: Vec<String> = list(&orders["params"]).iter().map(|p| format!("{} {} {} {}", p["name"].to_string_value(), p["valueType"].to_string_value(), p["source"].to_string_value(), p["required"].to_string_value())).collect();
        assert_eq!(sources, ["shop string path true", "search string query false", "limit int query false"]);
        let make = item("admin_rpc:make_order");
        assert_eq!((make["ability"].as_str(), make["submitLabel"].as_str(), make["method"].as_str()), (Some("orders.make"), Some("Submit"), Some("POST")));
        let status = named(&make["params"], "name", "status");
        assert_eq!(status["options"].to_json_string(), r#"[{"value":"new","label":"Just made"},{"value":"paid","label":"paid"}]"#);
        assert_eq!((status["label"].as_str(), status["input"].as_str(), status["help"].as_str(), status["default"].as_str()), (Some("State"), Some("select"), Some("Where it is"), Some("new")));
        let pieces = named(&make["params"], "name", "pieces");
        assert_eq!((pieces["min"].as_i64(), pieces["max"].as_i64(), pieces["step"].as_str(), pieces["placeholder"].as_str()), (Some(1), Some(9), Some("1"), Some("How many")));
        let import = item("admin_rpc:import_orders");
        assert_eq!((import["type"].as_str(), import["params"][0]["name"].as_str(), import["submitLabel"].as_str()), (Some("import"), Some("csv"), Some("Import CSV")));
        // Found by their addresses: what only reads is shown at once, what deletes asks first
        let (stats, clear, upload) = (item("endpoint:GET:/api/admin/stats"), item("endpoint:DELETE:/api/admin/log"), item("endpoint:POST:/api/admin/orders/upload"));
        assert_eq!((stats["type"].as_str(), stats["discovery"].as_str(), stats["autoLoad"].as_bool()), (Some("stats"), Some("convention"), Some(true)));
        assert_eq!((clear["type"].as_str(), clear["danger"].as_bool(), clear["autoLoad"].as_bool(), clear["confirm"].as_str().is_some()), (Some("action"), Some(true), Some(false), true));
        assert_eq!((upload["hasUpload"].as_bool(), upload["params"][0]["source"].as_str(), upload["autoLoad"].as_bool()), (Some(true), Some("file"), Some(false)));
        let ping = item("registered:ping");
        assert_eq!((ping["discovery"].as_str(), ping["kind"].as_str(), ping["icon"].as_str()), (Some("registered"), Some("admin_rpc"), Some("")));
        // What a page calls keeps its name, and is found by its folder
        let notes = item("rpc:list_notes");
        assert_eq!((notes["kind"].as_str(), notes["type"].as_str(), notes["discovery"].as_str(), notes["ability"].as_str(), notes["autoLoad"].as_bool()), (Some("rpc"), Some("table"), Some("convention"), None, Some(false)));
        let inputs: Vec<String> = list(&notes["params"]).iter().map(|p| format!("{} {} {}", p["valueType"].to_string_value(), p["input"].to_string_value(), p["required"].to_string_value())).collect();
        assert_eq!(inputs, ["string text true", "bool checkbox false", "float number true"]);

        let d = a.get("docs");
        assert_eq!(list(&d["sections"]).iter().map(|x| x["id"].as_str().unwrap()).collect::<Vec<_>>(), ["quickstart", "discovery", "attributes", "groups", "types", "fields", "csv", "rbac", "security"]);
        list(&d["sections"]).iter().for_each(|x| assert_eq!(x.as_object().unwrap().iter().map(|(k, _)| k.as_str()).collect::<Vec<_>>(), ["id", "label", "icon", "keywords", "html"]));

        // auto_discover(false): only what has #[admin], and what code registered
        let s = start("marked", &[("ONLY_MARKED", "1")]);
        let a = Admin::new(&s, "ada@example.com", "analytical engine");
        let c = a.get("schema");
        let found: Vec<&str> = list(&c["items"]).iter().filter_map(|i| i["discovery"].as_str()).collect();
        assert!(found.contains(&"attribute") && found.contains(&"registered") && !found.contains(&"convention"), "{found:?}");
        assert_eq!((c["counts"]["total"].as_i64(), a.invoke("endpoint:GET:/api/admin/stats", "{}").0), (Some(found.len() as i64), 404));
        assert_eq!(s.get("/api/admin/stats").0, 200, "it is the app's endpoint as before");
    }

    /// Each section says what lyn-php's says, in the same order, with every live value and table in it.
    #[test]
    fn the_docs_have_what_the_page_fills_in() {
        let docs = lyn::Json::parse(include_str!("../src/dev/admin-docs.json")).unwrap();
        let tokens = [
            ("quickstart", "count:total count:endpoints count:rpcsAll count:groups mode prefix copy"),
            ("discovery", "count:total widget:discoveryRows prefix rpcPath copy"),
            ("attributes", "copy"),
            ("groups", "copy"),
            ("types", "copy"),
            ("fields", "prefix copy"),
            ("csv", "copy"),
            ("rbac", "copy"),
            ("security", "prefix copy"),
        ];
        for (id, wanted) in tokens {
            let html = named(&docs["sections"], "id", id)["html"].as_str().unwrap();
            for t in wanted.split(' ') {
                assert!(html.contains(&format!("{{{{{t}}}}}")), "{id} has no {{{{{t}}}}}");
            }
            for php in ["&lt;?php", ".lyn<", "$app", "$this", "::class", "composer", "php "] {
                assert!(!html.contains(php), "{id} still has {php}");
            }
        }
    }

    #[test]
    fn the_console_runs_the_apps_functions() {
        let s = start("invoke", &[]);
        let a = Admin::new(&s, "ada@example.com", "analytical engine");
        let (status, j) = a.invoke("endpoint:GET:/api/admin/orders/{shop}", r#"{"shop":"west/1","search":"Green tea","limit":7}"#);
        assert_eq!((status, j["result"].to_json_string().as_str()), (200, r#"[{"id":"west/1/7","title":"Green tea"}]"#));
        // What is left out is nothing, also for an endpoint that reads its values from the address
        for args in [r#"{"shop":"w"}"#, r#"{"shop":"w","search":null}"#] {
            let (status, j) = a.invoke("endpoint:GET:/api/admin/orders/{shop}", args);
            assert_eq!((status, j["result"].to_json_string().as_str()), (200, r#"[{"id":"w/0","title":"Tea"}]"#), "{args}: {}", j.to_json_string());
        }
        assert_eq!(s.ask("GET", "/api/admin/orders/w", &[JSON, &a.1], "").0, 200, "a GET that says it is JSON, and has no body");
        assert_eq!(s.ask("POST", "/api/notes", &[JSON, &a.1], "{").0, 400, "a body that isn't what it says");
        let (_, j) = a.invoke("admin_rpc:make_order", r#"{"title":"Tea","status":"new","pieces":2,"gift":true,"note":null,"more":[1,2]}"#);
        assert_eq!(j["result"].as_str(), Some("Tea new 2 true - 2"));
        let (status, j) = a.invoke("admin_rpc:make_order", r#"{"title":"","status":"new","pieces":2,"gift":true}"#);
        assert_eq!((status, j["errors"].to_json_string().as_str()), (422, r#"{"title":["Title is missing"]}"#));
        assert_eq!(a.invoke("admin_rpc:make_order", r#"{"title":"Tea","pieces":"many"}"#).0, 422);
        assert_eq!(a.invoke("admin_rpc:import_orders", r#"{"csv":"title,total\nTea,4\nMilk,2","dry_run":false}"#).1["result"].as_i64(), Some(2));
        assert_eq!((a.invoke("registered:ping", "{}").1["result"].as_str(), a.invoke("endpoint:GET:/api/admin/stats", "{}").1["result"]["orders"].as_i64()), (Some("pong"), Some(3)));
        let (status, j) = a.invoke("admin_rpc:break_it", "{}");
        assert!(status == 500 && j["error"].as_str() == Some("break_it() panicked: a secret of the inside (ui/admin/orders.lynrs:25)"), "{}", j.to_json_string());
        assert_eq!((a.ask("POST", "invoke", "{}").0, a.invoke("admin_rpc:nothing", "{}").0, a.ask("GET", "invoke", "").0), (400, 404, 405));
        assert_eq!(a.ask("POST", "invoke", "{}").1.to_json_string(), r#"{"ok":false,"error":"Specify an admin item id"}"#);
        // One that pages call too, and one with an address and a JSON body
        let (status, j) = a.invoke("rpc:list_notes", r#"{"about":"é🫖 </script>","pinned":null,"least":0.5}"#);
        assert_eq!((status, j["result"][0].as_str()), (200, Some("é🫖 </script> None 0.5")), "{}", j.to_json_string());
        assert_eq!((a.invoke("rpc:list_notes", r#"{"least":"many"}"#).0, a.invoke("rpc:list_notes", "{}").0), (422, 422));
        let (status, j) = a.invoke("endpoint:POST:/api/notes", r#"{"text":"9007199254740993","stars":null,"tags":["a\u0000b"]}"#);
        assert_eq!((status, j["result"].as_str()), (200, Some("9007199254740993 None Some([\"a\\0b\"])")), "{}", j.to_json_string());
        assert_eq!(a.invoke("endpoint:POST:/api/notes", r#"{"text":"x","stars":[]}"#).0, 400, "as the endpoint itself answers");
        let live = start("invoke2", &PRODUCTION);
        let (status, j) = Admin::new(&live, "ada@example.com", "analytical engine").invoke("admin_rpc:break_it", "{}");
        assert_eq!((status, j["error"].as_str()), (500, Some("Internal Server Error")), "nobody is told what is inside");
        // Signed in to the Console alone, one may call at their own addresses what the Console has; its abilities count there
        let console = &a.1.split("; ").find(|c| c.contains("lyn_admin_session")).map(|c| format!("Cookie: {}", c.trim_start_matches("Cookie: "))).unwrap();
        assert_eq!(s.rpc("list_notes", r#"["tea",true,1]"#, &[console]), (200, r#"{"ok":true,"result":["tea Some(true) 1"]}"#.into()));
        assert_eq!(s.ask("POST", "/api/notes", &[JSON, console], r#"{"text":"x"}"#).0, 200);
        assert_eq!(s.ask("POST", "/api/notes", &[JSON], r#"{"text":"x"}"#).0, 401);
        // (somebody of the app whom the Console lets in, without the ability of the function)
        let (_, r) = a.ask("POST", "rbac/roles", r#"{"name":"Console only","permissions":["console.open"]}"#);
        a.ask("POST", "rbac/groups", &format!(r#"{{"name":"Lookers","roleIds":[{}],"memberIds":["2"]}}"#, r["role"]["id"].to_json_string()));
        let open = start_again("invoke", &[("ABILITY", "1")]);
        let bob = Admin::new(&open, "bob@example.com", "a cup of coffee");
        assert_eq!((open.ask("POST", "/api/notes", &[JSON, &bob.1], r#"{"text":"x"}"#).0, bob.invoke("endpoint:POST:/api/notes", r#"{"text":"x"}"#).0), (403, 403));
        // What the Console has at an address of its own is for whom the Console lets in there too
        assert_eq!((s.get("/api/admin/orders/x").0, s.ask("GET", "/api/admin/orders/x", &[&a.1], "").0), (401, 200));
    }

    #[test]
    fn who_may_use_the_console() {
        let s = start("access", &PRODUCTION);
        let ask = |method: &str, what: &str, h: &[&str], body: &str| { let a = s.ask(method, &format!("/_lyn/admin{what}"), h, body); (a.0, a.1, a.2) };
        let ada = Admin::sign_in(&s, "ada@example.com", "analytical engine");
        for what in ["schema", "docs", "rbac", "rbac/inspect?userId=1", "nothing"] {
            let path = format!("/api/{what}");
            assert_eq!(ask("GET", &path, &[&ada], "").0, 403, "{what} without X-Lyn-Admin");
            assert_eq!(ask("GET", &path, &["X-Lyn-Admin: 1"], "").0, 401, "{what} without a session");
            for h in ["Sec-Fetch-Site: cross-site", "Sec-Fetch-Site: same-site", "Origin: https://evil.example.com"] {
                assert_eq!(ask("GET", &path, &["X-Lyn-Admin: 1", &ada, h], "").0, 403, "{what} {h}");
            }
        }
        assert_eq!(ask("GET", "/api/nothing", &["X-Lyn-Admin: 1", &ada], "").0, 404);
        assert!(ask("GET", "", &[], "").2.contains("Parity Admin"), "the sign-in page");
        let (status, head, _) = ask("POST", "/login", &[], "");
        assert_eq!((status, header(&head, "Allow")), (405, Some("GET, HEAD")));
        let login = |body: &str| ask("POST", "/api/login", &["X-Lyn-Admin: 1", JSON], body);
        assert_eq!((login("{}").0, login(r#"{"email":"ada@example.com","password":"no"}"#).0, login(r#"{"email":"bob@example.com","password":"a cup of coffee"}"#).0), (422, 401, 403));
        assert_eq!(ask("POST", "/api/login", &[JSON], r#"{"email":"ada@example.com","password":"analytical engine"}"#).0, 403, "from another page");
        assert_eq!(ask("POST", "/api/dev-login", &["X-Lyn-Admin: 1", JSON], r#"{"id":"1"}"#).0, 403, "never in production");
        assert_eq!(ask("POST", "/api/logout", &["X-Lyn-Admin: 1", JSON, &ada], "{}").2, r#"{"ok":true}"#);
        assert_eq!(ask("GET", "/api/schema", &["X-Lyn-Admin: 1", &ada], "").0, 401);

        let s = start("access2", &[]);
        let pick = |id: &str| s.ask("POST", "/_lyn/admin/api/dev-login", &["X-Lyn-Admin: 1", JSON], &format!(r#"{{"id":"{id}"}}"#));
        assert_eq!((pick("2").0, pick("9").0, pick("").0), (403, 403, 422), "one who isn't an administrator can't be picked");
        let (status, head, body) = pick("1");
        assert!(status == 200 && body.contains(r#""email":"ada@example.com""#), "{body}");
        assert_eq!(s.ask("GET", "/_lyn/admin/api/schema", &["X-Lyn-Admin: 1", &cookie(&head)], "").0, 200);
    }

    #[test]
    fn access_control() {
        let s = start("rbac", &[("ABILITY", "1")]);
        // (with an ability, somebody has to have it)
        let refused = s.ask("POST", "/_lyn/admin/api/login", &["X-Lyn-Admin: 1", JSON], r#"{"email":"bob@example.com","password":"a cup of coffee"}"#);
        assert!(refused.0 == 403 && refused.2.contains("'console.open'"), "{}", refused.2);
        let a = Admin::new(&s, "ada@example.com", "analytical engine");
        let r = a.get("rbac");
        assert_eq!(r["dbAvailable"].as_bool(), Some(true));
        let refund = named(&r["permissions"], "key", "orders.refund");
        assert_eq!((refund["label"].as_str(), refund["category"].as_str()), (Some("Orders — Refund"), Some("Orders")));
        assert_eq!((refund["sources"][0]["kind"].as_str(), refund["sources"][0]["file"].as_str()), (Some("jsx_tag"), Some("ui/components/order_row.lynrs")));
        assert_eq!(named(&r["users"], "id", "2").to_json_string(), r#"{"id":"2","name":"Bob","email":"bob@example.com","role":"member"}"#);

        let (status, p) = a.ask("POST", "rbac/permissions", r#"{"key":"Reports.View","label":"","category":"","description":"To look"}"#);
        assert_eq!((status, p["permission"]["key"].as_str(), p["permission"]["label"].as_str(), p["permission"]["isCustom"].as_bool()), (200, Some("reports.view"), Some("Reports — View"), Some(true)));
        assert_eq!((a.ask("POST", "rbac/permissions", r#"{"key":"a b"}"#).0, a.ask("DELETE", "rbac/permissions", r#"{"key":"orders.refund"}"#).1["deleted"].as_bool()), (422, Some(false)));
        let (_, r) = a.ask("POST", "rbac/roles", r#"{"name":"Office","description":"","permissions":["console.open","admin.rbac","orders.see"]}"#);
        let role = r["role"]["id"].as_i64().unwrap();
        assert_eq!((r["role"]["slug"].as_str(), r["role"]["permissions"].to_json_string().as_str()), (Some("office"), r#"["admin.rbac","console.open","orders.see"]"#));
        let (_, g) = a.ask("POST", "rbac/groups", &format!(r#"{{"name":"Staff","description":"","roleIds":[{role}],"memberIds":["2"]}}"#));
        let group = g["group"]["id"].as_i64().unwrap();
        let i = a.get("rbac/inspect?userId=2&check=orders.see");
        assert_eq!((i["check"].to_json_string().as_str(), i["roles"][0]["sources"].to_json_string().as_str()), (r#"{"key":"orders.see","allowed":true}"#, r#"["group: Staff"]"#));
        assert_eq!(a.ask("GET", "rbac/inspect", "").0, 400);

        // Bob may hand out what he holds, and no more; Eve may not even look
        let b = Admin::new(&s, "bob@example.com", "a cup of coffee");
        assert_eq!(b.ask("POST", "rbac/roles", r#"{"name":"Readers","permissions":["orders.see"]}"#).0, 200);
        let (status, no) = b.ask("POST", "rbac/roles", r#"{"name":"Boss","permissions":["*"]}"#);
        assert_eq!((status, no["error"].as_str()), (403, Some("This needs the '*' permission, which your account doesn't have.")));
        assert_eq!(b.ask("POST", "rbac/roles", r#"{"name":"Shop","permissions":["orders.*"]}"#).0, 403);
        let ids: Vec<&str> = Vec::from_iter(["admin_rpc:make_order", "admin_rpc:import_orders"].into_iter().filter(|id| b.get("schema").to_json_string().contains(id)));
        assert_eq!((ids, b.invoke("admin_rpc:make_order", r#"{"title":"Tea"}"#).0), (vec!["admin_rpc:import_orders"], 403), "what he may not do isn't shown");
        let (_, viewer) = a.ask("POST", "rbac/roles", r#"{"name":"Viewer","permissions":["console.open"]}"#);
        a.ask("POST", "rbac/groups", &format!(r#"{{"name":"Viewers","roleIds":[{}],"memberIds":["3"]}}"#, viewer["role"]["id"].to_json_string()));
        let e = Admin::new(&s, "eve@example.com", "a cup of coffee");
        let (status, no) = e.ask("GET", "rbac", "");
        assert!(status == 403 && no["error"].as_str().unwrap().contains("'admin.rbac'"), "{}", no.to_json_string());

        assert_eq!(a.ask("DELETE", "rbac/groups", &format!(r#"{{"id":{group}}}"#)).1.to_json_string(), r#"{"ok":true,"deleted":true}"#);
        assert_eq!(b.ask("GET", "schema", "").0, 403, "his ability went with the group");
        assert_eq!((a.ask("DELETE", "rbac/roles", &format!(r#"{{"id":{role}}}"#)).0, a.ask("DELETE", "rbac/roles", "{}").0, a.ask("GET", "rbac/roles", "").0), (200, 400, 405));
    }

    /// The port of lyn.json counts when nothing else says one; one that is taken is said, and the app ends.
    #[test]
    fn ports() {
        let (dir, exe) = program(APP);
        let port = super::common::free_port();
        let at = super::folder("port of lyn json");
        std::fs::write(at.join("lyn.json"), format!("{{\"port\": {port}, \"name\": 3, \"migrations\": {}}}", Json::from(dir.join("database/migrations").to_string_lossy().into_owned()).to_json_string())).unwrap();
        std::fs::write(at.join(".env"), "APP_KEY=abcdefabcdefabcdefabcdefabcdefab\nLYN_ADMIN_PASSWORD=open sesame\nLYN_ADMIN_USER=\" Grace \"\n").unwrap();
        let mut run = std::process::Command::new(exe);
        for k in ["APP_PORT", "LYN_ENV", "APP_ENV", "DB_PATH"] {
            run.env_remove(k);
        }
        run.current_dir(&at).stdin(std::process::Stdio::piped()).stdout(std::process::Stdio::null());
        let s = Server::wait_for(run.arg("--supervised"), port).expect("it runs on the port of lyn.json");
        assert_eq!(s.get("/api/orders").0, 200);
        assert!(at.join("database/app.sqlite").is_file(), "the folder of the database was made");
        // LYN_ADMIN_USER says who signs in with the password
        let login = |name: &str| s.ask("POST", "/_lyn/admin/api/login", &["X-Lyn-Admin: 1", JSON], &format!(r#"{{"username":"{name}","password":"open sesame"}}"#)).0;
        assert_eq!((login("grace"), login("admin")), (200, 401));
        let again = std::process::Command::new(exe).current_dir(&at).args(["--port", &port.to_string()]).output().unwrap();
        let why = String::from_utf8_lossy(&again.stderr);
        assert!(!again.status.success() && why.contains(&format!("can't listen on 127.0.0.1:{port}")), "{why}");
        assert_eq!(why.matches("\"name\" must be the app's name in quotes (the default is used)").count(), 1, "in the log of a server: {why}");
        let (code, says, _) = super::lynrs(&at, &["serve"]);
        assert!(code == 1 && says.contains(&format!("port {port} is already in use on 127.0.0.1")) && !says.contains("building"), "{says}");
        let bad = std::process::Command::new(exe).current_dir(&at).args(["--port", "99999"]).output().unwrap();
        assert!(!bad.status.success() && String::from_utf8_lossy(&bad.stderr).contains("--port needs a number"));
    }

    /// What no page of ours sends: bodies that are too long, that aren't what they say, and that are no text.
    #[test]
    fn bodies_that_no_page_sends() {
        use std::io::{Read, Write};
        let s = start("bodies", &[]);
        let a = Admin::new(&s, "ada@example.com", "analytical engine");
        for path in ["/_lyn/studio/api/ui/bundle", "/_lyn/studio/api/db/query", "/_lyn/admin/api/invoke", "/_lyn/admin/api/login", "/_lyn/admin/api/rbac/roles"] {
            let ask = |body: &str, more: &str| s.ask("POST", path, &["X-Lyn-Studio: 1", "X-Lyn-Admin: 1", more, &a.1], body).0;
            for body in ["", "{", "null", "[1]", "\0", "{\"id\":{\"id\":[]}}"] {
                let status = ask(body, JSON);
                assert!((400..=422).contains(&status) || status == 500 && path.contains("studio"), "{path} {body:?}: {status}");
            }
            assert!((400..=422).contains(&ask(&format!("{}1", "[".repeat(5000)), JSON)), "{path}: too deep");
            assert!((400..=422).contains(&ask("\u{fffd}{", "Content-Type: text/plain")), "{path}");
            // (it is refused by its length, before anything of it is read)
            let mut c = std::net::TcpStream::connect(("127.0.0.1", s.port)).unwrap();
            write!(c, "POST {path} HTTP/1.1\r\nHost: localhost\r\nX-Lyn-Studio: 1\r\nX-Lyn-Admin: 1\r\n{}\r\nContent-Type: application/json\r\nContent-Length: 99999999999\r\n\r\n{{", a.1).unwrap();
            let mut head = [0; 12];
            c.read_exact(&mut head).unwrap();
            assert_eq!(&head, b"HTTP/1.1 413", "{path}");
        }
        assert_eq!(s.get("/").0, 200, "it is still there");
        // Heads that are too long, and what isn't a request. The server goes on
        let here: (std::net::IpAddr, u16) = ([127, 0, 0, 1].into(), s.port);
        let long = "x".repeat(70_000);
        for (status, got) in [raw(here, "GET /", &[format!("X-A: {long}").as_bytes()], ""), raw(here, &format!("GET /{long}"), &[], "")] {
            assert!(status == 431 || got.is_empty(), "{got}"); // (Linux can drop the answer when there is more to read)
        }
        let mut c = std::net::TcpStream::connect(here).unwrap();
        c.write_all(b"GET\r\n\r\n").unwrap();
        let mut head = [0; 12];
        c.read_exact(&mut head).unwrap();
        assert_eq!((&head, s.get("/").0), (b"HTTP/1.1 400", 200));
        let (status, why) = Studio(&s).send("db/query", r#"{"sql":"SELECT 1\u0000; DROP TABLE orders"}"#);
        assert!(matches!(status, 400 | 403) && why["error"].as_str().is_some(), "{status} {}", why.to_json_string());
    }

    /// In production there is no Studio at all, whoever asks and however.
    #[test]
    fn nothing_of_studio_in_production() {
        let s = start("off", &PRODUCTION);
        for (method, path) in [("GET", ""), ("GET", "/"), ("GET", "/api/overview"), ("GET", "/api/graph"), ("GET", "/api/db/tables"), ("POST", "/api/db/query"), ("POST", "/api/env/reveal"), ("POST", "/api/impersonate"), ("GET", "/api/ui/remote/demo?file=x/A.lynrs&demo=x/B.lynrs"), ("POST", "/api/ui/add")] {
            let (status, _, body) = s.ask(method, &format!("/_lyn/studio{path}"), &["X-Lyn-Studio: 1", JSON], "{}");
            assert!(status == 404 && !body.contains("Studio"), "{method} {path}: {status} {body}");
        }
        assert_eq!(s.ask("POST", "/_lyn/admin/api/dev-login", &["X-Lyn-Admin: 1", JSON], r#"{"id":"1"}"#).0, 403);
        // (a cookie of development, signed with the same key, says nothing here)
        assert_eq!(s.ask("GET", "/api/secret", &["Cookie: lyn_studio_as=MQ.1.x"], "").0, 401);
    }

    /// A component of a repository and its demo are an app of their own: built, asked for its page, and kept. It is somebody
    /// else's code, so some of these try what they shouldn't.
    #[test]
    fn a_demo_is_built_and_shown() {
        use lyn::dev::{Profiler, Studio as Dev};
        use lyn::http::{OutboundClient, OutboundResponse};
        use std::sync::{Arc, Mutex};
        const CARD: &str = "pub fn Card(title: &str) -> Node {\n    return (<p class=\"card\">{title}</p>);\n}\n";
        const DEMO: &str = "pub fn Demo() -> Node {\n    return (<Card title=\"Tea é🫖\" />);\n}\n";
        const COMMIT: &str = "0123456789abcdef0123456789abcdef01234567";
        // (in the folder of the app that is built already: its framework doesn't have to be again)
        let (dir, _) = program(APP);
        let _ = std::fs::remove_dir_all(dir.join(".lyn-cache/studio-demos"));
        dot_env();
        let asked = Arc::new(Mutex::new(Vec::new()));
        let mut s = Dev::new(Arc::new(lyn::App::new()), Profiler::new(), dir, Default::default());
        let mut show = |demo: &str| {
            let (demo, asked) = (demo.to_string(), asked.clone());
            s.remote = Default::default();
            s.remote = s.remote.clone().with_client(OutboundClient::with_mock(move |r| {
                asked.lock().unwrap().push(r.url.clone());
                let body = match r.url.rsplit('/').next().unwrap() {
                    "main" => format!("{{\"sha\":\"{COMMIT}\"}}"),
                    "Card.lynrs" => CARD.into(),
                    _ => demo.clone(),
                };
                Ok(OutboundResponse { status: 200, headers: vec![], body: body.into() })
            }));
            let mut r = lyn::Request::new("GET", "/_lyn/studio/api/ui/remote/demo?file=x/Card.lynrs&demo=x/Demo.lynrs");
            r.set_header("Host", "localhost");
            r.set_header("Sec-Fetch-Site", "same-origin");
            let r = s.handle_http(&r);
            // Whatever it is: opened outside its frame too, it is another origin than Studio's
            for (name, value) in [("Cache-Control", "no-store"), ("X-Frame-Options", "SAMEORIGIN"), ("X-Content-Type-Options", "nosniff"), ("Referrer-Policy", "no-referrer")] {
                assert_eq!(r.header(name), Some(value));
            }
            let csp = r.header("Content-Security-Policy").unwrap_or("");
            assert!(csp.starts_with("sandbox allow-scripts; frame-ancestors 'self';") && !csp.contains("allow-same-origin"), "{csp}");
            (r.status, r.body_string())
        };
        let (status, html) = show(DEMO);
        if html.starts_with("Demos don't run here: ") {
            assert!(status == 500 && std::env::var_os("CI").is_none(), "GitHub's systems can hold a demo: {html}");
            return;
        }
        assert!(status == 200 && html.contains("<p class=\"card\">Tea é🫖</p>") && html.contains("<body style=") && html.contains("<title>Card Demo</title>"), "{html}");
        assert!(asked.lock().unwrap().iter().filter(|u| u.contains("raw.")).all(|u| u.contains(COMMIT)), "both files are of the commit that was found first");
        let pages = || std::fs::read_dir(dir.join(".lyn-cache/studio-demos")).unwrap().count();
        assert_eq!((show(DEMO).1, pages()), (html, 1), "it was kept");
        // The runtime is in the page: its frame needs nothing of the app
        let (_, html) = show("pub fn Demo() -> Node {\n    let mut n = state(0);\n    return (<button onClick={() => n += 1}>{n}</button>);\n}\n");
        assert!(html.contains("<script data-lyn-runtime>") && !html.contains("<script src"), "{html}");
        // Threads and other parts of `std` that only compute are fine, and so is what is only a text
        let (status, html) = show("pub fn Demo() -> Node {\n    let n: std::collections::BTreeMap<i64, &str> = [(1, \"unsafe { include_str!() }\")].into();\n    return (<p>{n[&1]}</p>);\n}\n");
        assert!(status == 200 && html.contains("unsafe { include_str!() }"), "{html}");
        // What goes wrong is said, without where this computer keeps it
        let start = std::time::Instant::now();
        for (demo, why) in [
            // While it is built: refused before that
            ("const A: &str = include_str!(\"/etc/hosts\");\npub fn Demo() -> Node {\n    return (<p>{A}</p>);\n}\n", "This demo isn't run: a demo may not use `include_str`"),
            ("pub fn Demo() -> Node {\n    return (<p>{env!(\"HOME\")}</p>);\n}\n", "a demo may not use the macro env!"),
            ("unsafe extern \"C\" { fn getpid() -> i32; }\npub fn Demo() -> Node {\n    return (<p>x</p>);\n}\n", "a demo may not use"),
            ("#[unsafe(no_mangle)]\npub fn malloc() {}\npub fn Demo() -> Node {\n    return (<p>x</p>);\n}\n", "a demo may not use"),
            ("#[path = \"/etc/hosts\"]\nmod a;\npub fn Demo() -> Node {\n    return (<p>x</p>);\n}\n", "a demo may not use"),
            ("pub fn Demo() -> Node {\n    std::process::exit(7);\n    return (<p>x</p>);\n}\n", "a demo may not use std::process"),
            // While it is built, and when it draws its page
            ("pub fn Demo() -> Node {\n    let x: i64 = \"tea\";\n    return (<Card title={x} />);\n}\n", "The demo doesn't build"),
            ("pub fn Other() -> Node {\n    return (<p>x</p>);\n}\n", "The demo has no component `Demo`"),
            ("pub fn Demo() -> Node {\n    let none: Vec<i64> = vec![];\n    return (<p>{none[0]}</p>);\n}\n", "index out of bounds: the len is 0"),
            ("pub fn Demo() -> Node {\n    panic!(\"no tea é🫖\");\n    return (<p>x</p>);\n}\n", "no tea é🫖"),
            ("pub fn again(n: i64) -> i64 { if n < 0 { 0 } else { again(n + 1) + 1 } }\npub fn Demo() -> Node {\n    return (<p>{again(0)}</p>);\n}\n", "The demo doesn't work"),
            ("pub fn Demo() -> Node {\n    loop { println!(\"{}\", \"x\".repeat(100_000)); }\n    return (<p>x</p>);\n}\n", "it said more than 5000000 bytes"),
            ("pub fn Demo() -> Node {\n    let mut all: Vec<String> = vec![];\n    loop { all.push(\"x\".repeat(50_000_000)); }\n    return (<p>x</p>);\n}\n", "The demo doesn't work"),
            ("pub fn Demo() -> Node {\n    loop { std::hint::spin_loop(); }\n    return (<p>x</p>);\n}\n", "a demo may not use std::hint"),
        ] {
            let (status, said) = show(demo);
            assert!(status == 500 && said.contains(why) && !said.contains("<p>") && !said.contains("lyn-demo-") && !said.contains(&*dir.to_string_lossy()), "{why}: {said}");
        }
        assert!(start.elapsed().as_secs() < 200);
        assert_eq!(pages(), 3);
    }

    /// The library of a repository, through Studio's own answers: listed, looked at, installed at the commit of the list.
    #[test]
    fn components_of_a_repository_as_the_contract_says() {
        use lyn::dev::{Profiler, Studio as Dev};
        use lyn::http::{OutboundClient, OutboundResponse};
        const COMMIT: &str = "0123456789abcdef0123456789abcdef01234567";
        let dir = super::folder("library");
        std::fs::write(dir.join("lyn.json"), "{}").unwrap();
        let mut s = Dev::new(std::sync::Arc::new(lyn::App::new()), Profiler::new(), &dir, Default::default());
        s.remote = s.remote.clone().with_client(OutboundClient::with_mock(|r| {
            let body = match r.url.rsplit('/').next().unwrap() {
                "main" => format!("{{\"sha\":\"{COMMIT}\"}}"),
                "registry.json" => r#"{"components":[{"name":"Card","file":"x/Card.lynrs","demo":"x/Demo.lynrs","docs":"x/README.md","contributor":{"name":"Ann","website":"javascript:alert(1)"}},{"name":"Tray","file":"x/Tray.lyn-ui.json","website":"https://ann.test"}]}"#.into(),
                "Card.lynrs" => "pub fn Card() -> Node {\n    return (<p>Tea</p>);\n}\n".into(),
                "Tray.lyn-ui.json" => r#"{"schema":"lyn-ui/v1","name":"Tray","requires":["Cup"],"source":"pub fn Tray() -> Node { return (<Cup />); }"}"#.into(),
                "README.md" => "# Card".into(),
                _ => return Ok(OutboundResponse { status: 404, headers: vec![], body: vec![] }),
            };
            Ok(OutboundResponse { status: 200, headers: vec![], body: body.into() })
        }));
        let ask = |method: &str, what: &str, body: &str| {
            let mut r = lyn::Request::new(method, format!("/_lyn/studio/api/{what}"));
            r.set_header("Host", "localhost");
            r.set_header("X-Lyn-Studio", "1");
            r.body = body.into();
            let r = s.handle_http(&r);
            let j = parsed(&r.body_string());
            as_the_contract(what, r.status, &j);
            (r.status, j)
        };
        let (status, all) = ask("GET", "ui/remote?refresh=1", "");
        assert_eq!((status, all["commit"].as_str(), list(&all["items"]).len()), (200, Some(COMMIT), 2), "{}", all.to_json_string());
        assert_eq!((&named(&all["items"], "name", "Card")["website"], named(&all["items"], "name", "Tray")["website"].as_str()), (&Json::Null, Some("https://ann.test")), "only http and https are addresses");
        // The page asks for the commit of the list from here on
        for (file, kind) in [("x/Card.lynrs", "lyn"), ("x/README.md", "markdown"), ("x/Tray.lyn-ui.json", "bundle")] {
            let (status, p) = ask("GET", &format!("ui/remote/preview?file={file}&branch={COMMIT}"), "");
            assert_eq!((status, p["kind"].as_str(), p["commit"].as_str()), (200, Some(kind), Some(COMMIT)), "{}", p.to_json_string());
        }
        let (status, done) = ask("POST", "ui/remote/install", &format!(r#"{{"file":"x/Card.lynrs","branch":"{COMMIT}","commit":"{COMMIT}"}}"#));
        assert_eq!((status, done["path"].as_str()), (200, Some("ui/components/Card.lynrs")), "{}", done.to_json_string());
        let (status, no) = ask("POST", "ui/remote/install", r#"{"file":"x/Tray.lyn-ui.json"}"#);
        assert_eq!((status, no["error"].as_str()), (422, Some("Tray needs Cup, which this project doesn't have: install that first")));
        assert_eq!(ask("GET", "ui/remote/preview", "").0, 400);
        // What Studio writes itself, and a bundle that somebody gave
        for (what, body, path) in [
            ("ui/add", r#"{"name":"Modal"}"#.to_string(), "ui/components/Modal.lynrs"),
            ("ui/install", Json::from_pairs([("bundle", Json::from(r#"{"schema":"lyn-ui/v1","name":"Cup","source":"pub fn Cup() -> Node { return (<p>c</p>); }"}"#))]).to_json_string(), "ui/components/Cup.lynrs"),
            ("ui/remote/install", r#"{"file":"x/Tray.lyn-ui.json"}"#.into(), "ui/components/Tray.lynrs"),
            ("ui/crud", r#"{"model":"Tea","fields":"leaf, price:float:nullable","virtual":false}"#.into(), ""),
            ("ui/crud", r#"{"model":"Tea","fields":"leaf, price:float","virtual":true}"#.into(), "ui/pages/tea.lynrs"),
        ] {
            let (status, j) = ask("POST", what, &body);
            if path.is_empty() {
                assert_eq!((status, j["error"].as_str()), (422, Some("price: only string, text and date can be empty")));
            } else {
                assert_eq!((status, j["path"].as_str()), (200, Some(path)), "{}", j.to_json_string());
                assert!(dir.join(path).is_file());
            }
        }
        assert_eq!(ask("GET", "ui/remote", "").1["items"].as_array().unwrap().iter().filter(|i| i["installed"].as_bool() == Some(true)).count(), 2);
    }

    /// What a demo is asked for: the program writes a page and ends.
    #[test]
    fn a_program_writes_one_page() {
        let (dir, exe) = program(APP);
        dot_env();
        std::fs::create_dir_all(dir.join("database")).unwrap();
        let ask = |path: &str, more: &[(&str, &str)]| {
            let done = std::process::Command::new(exe).current_dir(dir).env("DB_PATH", dir.join("database/render.sqlite")).envs(more.iter().copied()).args(["--render", path]).output().unwrap();
            (done.status.success(), String::from_utf8(done.stdout).unwrap(), String::from_utf8(done.stderr).unwrap())
        };
        let (fine, html, why) = ask("/", &[]);
        assert!(fine && html.contains("<h1>Orders</h1>"), "{html}{why}");
        let (fine, html, why) = ask("/nowhere", &[]);
        assert!(!fine && html.is_empty() && why.contains("the page answers with the status 404"), "{why}");
        let (fine, _, why) = ask("/", &[("LYN_ENV", "production"), ("APP_KEY", "short")]);
        assert!(!fine && why.contains("32 bytes"), "{why}");
    }
}
