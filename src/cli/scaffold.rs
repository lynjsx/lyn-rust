//! `lynrs new`: an app with the folders and the lyn.json that every port of Lyn has (docs/project-structure.md).

use std::io::Write;
use std::path::Path;

use super::{first_positional, flag_value, has_flag, write_new};
use crate::compiler::source_file;
use crate::json::Json;
use crate::ui::crud::{BOOT, SETUP, SETUP_WITHOUT_DATABASE};

const GITIGNORE: &str = ".env\n.env.*\n!.env.example\n.lyn-cache/\ndatabase/*.sqlite\ndatabase/*.sqlite-*\n*.db\n*.db-shm\n*.db-wal\n*.pem\n*.key\n/storage/\n/target/\n/dist/\n";

const STYLE: &str = "body {
    max-width: 860px;
    margin: 2rem auto;
    padding: 0 1rem;
    font-family: system-ui, sans-serif;
    color: #0f172a;
}

button {
    padding: 0.5rem 1rem;
    border: 1px solid #cbd5e1;
    border-radius: 6px;
    cursor: pointer;
}
";

/// (`{title}` is the app's name)
const LAYOUT: &str = r#"// Around every page
pub fn Layout(children: Node) -> Node {
    Page::title({title});
    Page::head(<link rel="stylesheet" href="/style.css" />);
    return (<main>{children}</main>);
}
"#;

const NOT_FOUND: &str = r#"pub fn NotFound() -> Node {
    Page::title("Not found");
    return (
        <section>
            <h1>Nothing here</h1>
            <p>There is no page at {Page::path()}. <a href="/">Home</a></p>
        </section>
    );
}
"#;

const COUNTER: &str = r#"pub fn Counter(start: i64) -> Node {
    let mut count = state(start);
    return (<button onClick={|| count += 1}>Clicked {count} times</button>);
}
"#;

const INDEX: &str = r#"/// Runs on the server: the button below calls it.
pub fn save_name(name: &str) -> String {
    format!("Saved {}!", name.to_uppercase())
}

#[route("GET", "/")]
pub fn Index() -> Node {
    let mut name = state("Rustacean");
    let mut status = state("");
    return (
        <section>
            <h1>Hello, {name}!</h1>
            <input value={name} onInput={|e| name = e.target.value} />
            <button onClick={|| status = save_name(name)}>Save</button>
            <p>{status}</p>
            <Counter start={0} />
        </section>
    );
}
"#;

const INDEX_MINIMAL: &str = r#"#[route("GET", "/")]
pub fn Index() -> Node {
    return (
        <section>
            <h1>Hello, Lyn!</h1>
            <Counter start={0} />
        </section>
    );
}
"#;

const INDEX_API: &str = r#"#[route("GET", "/")]
pub fn Index() -> Node {
    return (
        <section>
            <h1>{title}</h1>
            <p>The API: <a href="/api/health" data-reload>/api/health</a> and <a href="/api/items" data-reload>/api/items</a></p>
            <Counter start={0} />
        </section>
    );
}
"#;

const ITEMS: &str = r#"use crate::bootstrap::db;

pub struct Item {
    pub id: i64,
    pub name: String,
}

#[route("GET", "/api/health")]
pub fn health() -> &'static str {
    "ok"
}

#[route("GET", "/api/items")]
pub fn list_items() -> Result<Vec<Item>, RpcError> {
    Ok(db().select("SELECT id, name FROM items ORDER BY id DESC LIMIT 200", &[])?)
}

/// `curl -H 'Content-Type: application/json' -d '{"name": "Tea"}' http://127.0.0.1:8080/api/items`
#[route("POST", "/api/items")]
#[rate_limit(max = 60, decay = 60)]
pub fn add_item(name: String) -> Result<Vec<Item>, RpcError> {
    let name = name.trim();
    if name.is_empty() || name.chars().count() > 255 {
        return Err(RpcError::new(422, "name has 1 to 255 letters"));
    }
    db().execute("INSERT INTO items (name) VALUES (?)", &[name.into()])?;
    list_items()
}
"#;

const ITEMS_TABLE: &str = "-- items
CREATE TABLE items (
    id INTEGER PRIMARY KEY AUTOINCREMENT,
    name VARCHAR(255) NOT NULL
);

-- down
DROP TABLE items;
";

/// `my-shop` as "My Shop".
pub(crate) fn app_title(folder: &str) -> String {
    let words: Vec<String> = folder
        .split(|c: char| !c.is_alphanumeric())
        .filter(|w| !w.is_empty())
        .map(|w| {
            let mut c = w.chars();
            c.next().map_or(String::new(), |f| f.to_uppercase().collect::<String>() + c.as_str())
        })
        .collect();
    if words.is_empty() { "Lyn App".into() } else { words.join(" ") }
}

/// lyn.json with every key there is, so that they are easy to find and change.
fn settings(title: &str, extension: &str) -> String {
    format!(
        r#"{{
  "name": {},
  "sources": {{ "ui": "" }},
  "pages": "ui/pages",
  "components": "ui/components",
  "extension": "{}",
  "public": "public",
  "cache": ".lyn-cache",
  "navigation": "spa",
  "bootstrap": "{}",
  "database": "database/app.sqlite",
  "migrations": "database/migrations",
  "port": 8080
}}
"#,
        Json::from(title).to_json_string(),
        extension,
        BOOT
    )
}

const USAGE: &str = "lynrs new <dir> [--minimal|--api] [--ext=lynrs|lrs] [--force]";

pub(super) fn new_app(args: &[String], secret: std::io::Result<String>, out: &mut dyn Write) -> u8 {
    let dir = first_positional(args, "");
    if dir.is_empty() {
        let _ = writeln!(out, "Usage: {}", USAGE);
        return 1;
    }
    if let Some(unknown) = args.iter().find(|a| a.starts_with("--") && !matches!(a.as_str(), "--minimal" | "--api" | "--force" | "--ext") && !a.starts_with("--ext=")) {
        let _ = writeln!(out, "[lynrs] there is no {}: {}", unknown, USAGE);
        return 1;
    }
    let asked = args.iter().any(|a| a == "--ext" || a.starts_with("--ext=")).then(|| flag_value(args, "--ext").unwrap_or(""));
    let Some(extension) = asked.map_or(Some(source_file::EXTENSIONS[0]), source_file::extension) else {
        let _ = writeln!(out, "[lynrs] Unknown extension '{}': Lyn's source files end in .{}", asked.unwrap_or(""), source_file::EXTENSIONS.join(" or ."));
        return 1;
    };
    let preset = match () {
        _ if has_flag(args, "--minimal") => "minimal",
        _ if has_flag(args, "--api") => "api",
        _ => "fullstack",
    };
    let root = Path::new(dir);
    if !has_flag(args, "--force") && std::fs::read_dir(root).is_ok_and(|mut d| d.next().is_some()) {
        let _ = writeln!(out, "Directory '{}' already exists and is not empty (pass --force).", dir);
        return 1;
    }
    // (never a secret that others could know)
    let key = match secret {
        Ok(s) => s,
        Err(e) => {
            let _ = writeln!(out, "[lynrs] could not make a secret for {}/.env: {}", dir, e);
            return 1;
        }
    };
    let whole = std::path::absolute(root).unwrap_or_else(|_| root.to_path_buf());
    let title = app_title(&whole.components().next_back().map(|c| c.as_os_str().to_string_lossy().into_owned()).unwrap_or_default());
    // (letters, digits and spaces: nothing that Rust or .env reads as something else)
    let quoted = format!("\"{}\"", title);

    let mut files = vec![
        ("lyn.json", settings(&title, extension)),
        (".env", format!("APP_NAME={}\nAPP_ENV=development\n# Signs sessions, tokens and links. Another one for each place the app runs\nAPP_KEY={}\n", quoted, key)),
        (".gitignore", GITIGNORE.into()),
        (BOOT, if preset == "minimal" { SETUP_WITHOUT_DATABASE } else { SETUP }.into()),
        ("public/style.css", STYLE.into()),
        ("ui/pages/layout.lynrs", LAYOUT.replace("{title}", &quoted)),
        ("ui/pages/not_found.lynrs", NOT_FOUND.into()),
        ("ui/components/counter.lynrs", COUNTER.into()),
    ];
    match preset {
        "minimal" => files.push(("ui/pages/index.lynrs", INDEX_MINIMAL.into())),
        "api" => files.extend([
            ("ui/pages/index.lynrs", INDEX_API.replace("{title}", &title)),
            ("ui/api/items.lynrs", ITEMS.into()),
            ("database/migrations/001_create_items.sql", ITEMS_TABLE.into()),
        ]),
        _ => files.push(("ui/pages/index.lynrs", INDEX.into())),
    }
    if preset != "api" {
        files.push(("database/migrations/.gitkeep", String::new()));
    }
    let mut written = Vec::new();
    for (name, text) in &files {
        // (with --force, a file that is there with the other extension is the one to replace)
        let path = if source_file::is(name) { source_file::target(root, source_file::bare(name), extension) } else { root.join(name) };
        if let Err(e) = write_new(&path, text, true) {
            let _ = writeln!(out, "[lynrs] {}", e);
            return 1;
        }
        written.push(path.strip_prefix(root).unwrap_or(&path).to_string_lossy().replace('\\', "/"));
    }
    let _ = writeln!(out, "Created {} ({}) in {}:", title, preset, dir);
    for name in &written {
        let _ = writeln!(out, "  + {}", name);
    }
    let _ = writeln!(out, "\nNext:\n  cd {}\n  lynrs serve\n  Open http://127.0.0.1:8080 and http://127.0.0.1:8080/_lyn/studio", dir);
    0
}
