//! `lynrs new`: an app with the folders and the lyn.json that every port of Lyn has (docs/project-structure.md).

use std::io::Write;
use std::path::Path;

use super::command_line::{lynrs, quoted as as_a_word};
use super::{first_positional, flag_value, has_flag, write_new, write_private};
use crate::compiler::{app_title, source_file};
use crate::json::Json;
use crate::ui::crud::{BOOT, SETUP, SETUP_WITHOUT_DATABASE};

const GITIGNORE: &str = ".env\n.env.*\n!.env.example\n.lyn-cache/\ndatabase/*.sqlite\ndatabase/*.sqlite-*\n*.db\n*.db-shm\n*.db-wal\n*.pem\n*.key\n/storage/\n/target/\n/dist/\n/build/\n";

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
            <p><a href="/register">Make an account</a> or <a href="/login">sign in</a>.</p>
        </section>
    );
}
"#;

const INDEX_SAAS: &str = r#"#[route("GET", "/")]
pub fn Index() -> Node {
    return (
        <section>
            <h1>{title}</h1>
            <Counter start={0} />
            <p><a href="/register">Make an account</a> or <a href="/login">sign in</a>, then see <a href="/projects">your projects</a>.</p>
        </section>
    );
}
"#;

/// The setup of an app whose visitors have accounts
const SETUP_WITH_ACCOUNTS: &str = r#"// What the app does before it serves: named by "bootstrap" in lyn.json
use std::sync::OnceLock;

use lyn::Setup;
use lyn::auth::AuthManager;
use lyn::db::Connection;

static DB: OnceLock<Connection> = OnceLock::new();
static AUTH: OnceLock<AuthManager> = OnceLock::new();

pub fn db() -> &'static Connection {
    DB.get().expect("setup() opens the database")
}

pub fn auth() -> &'static AuthManager {
    AUTH.get().expect("setup() makes it")
}

pub fn setup(s: &mut Setup) -> Result<(), String> {
    let db = s.open_db()?;
    s.migrate()?;
    // Accounts are the rows of `users`: they sign in with their address
    let _ = AUTH.set(s.open_auth()?);
    s.permissions.attach_db(db.clone())?;
    // Who has this role may do everything. Accounts get it in the Admin Console (/_lyn/admin, Access Control)
    if s.permissions.role_by_slug("admin").is_none() {
        let admin = s.permissions.create_role("Admin", "admin", "May do everything")?;
        s.permissions.set_role_permissions(admin.id, vec!["*".into()])?;
    }
    let _ = DB.set(db);
    Ok(())
}
"#;

/// (as `open_auth()` makes it where it isn't there)
const USERS_TABLE: &str = "-- users
CREATE TABLE users (
    id INTEGER PRIMARY KEY AUTOINCREMENT,
    email TEXT NOT NULL COLLATE NOCASE UNIQUE,
    name TEXT NOT NULL DEFAULT '',
    password_hash TEXT NOT NULL,
    roles TEXT NOT NULL DEFAULT '[]',
    created_at INTEGER NOT NULL DEFAULT (strftime('%s','now'))
);

-- down
DROP TABLE users;
";

const PROJECTS_TABLE: &str = "-- projects
CREATE TABLE projects (
    id INTEGER PRIMARY KEY AUTOINCREMENT,
    user_id INTEGER NOT NULL REFERENCES users (id) ON DELETE CASCADE,
    name VARCHAR(255) NOT NULL,
    created_at INTEGER NOT NULL DEFAULT (strftime('%s','now'))
);
CREATE INDEX projects_user ON projects (user_id);

-- down
DROP TABLE projects;
";

const LOGIN: &str = r#"use crate::bootstrap::auth;

/// Ten tries a minute for one account. It takes as long, and says the same, when there is no such account.
pub fn sign_in(email: &str, password: &str, req: &Request) -> Result<(), RpcError> {
    auth().sign_in(req, email, password)?;
    Ok(())
}

#[route("GET", "/login")]
pub fn LoginPage() -> Node {
    Page::title("Sign in");
    let mut email = state("");
    let mut password = state("");
    let mut problem = state("");
    return (
        <form onSubmit={|e| {
            e.prevent_default();
            match sign_in(email, password) { Ok(_) => load_page("/dashboard"), Err(e) => problem = e }
        }}>
            <h1>Sign in</h1>
            <p><label>Email <input name="email" type="email" autocomplete="username" required value={email} onInput={|e| email = e.target.value} /></label></p>
            <p><label>Password <input name="password" type="password" autocomplete="current-password" required value={password} onInput={|e| password = e.target.value} /></label></p>
            <button type="submit">Sign in</button>
            <p role="alert">{problem}</p>
            <p>No account yet? <a href="/register">Make one</a></p>
        </form>
    );
}
"#;

const REGISTER: &str = r#"use crate::bootstrap::auth;

/// A new account, which is signed in. Its password has 8 characters or more, and is hashed before anything is looked up:
/// the answer takes as long when the address has an account already.
#[rate_limit(max = 10, decay = 60)]
pub fn sign_up(name: &str, email: &str, password: &str, req: &Request) -> Result<(), RpcError> {
    let name = name.trim();
    if name.is_empty() || name.chars().count() > 80 {
        return Err(RpcError::new(422, "Give a name of 80 letters at most"));
    }
    let user = auth().sign_up(email, name, password)?;
    auth().start_session(req, &user.id)?;
    Ok(())
}

#[route("GET", "/register")]
pub fn RegisterPage() -> Node {
    Page::title("Make an account");
    let mut name = state("");
    let mut email = state("");
    let mut password = state("");
    let mut problem = state("");
    return (
        <form onSubmit={|e| {
            e.prevent_default();
            match sign_up(name, email, password) { Ok(_) => load_page("/dashboard"), Err(e) => problem = e }
        }}>
            <h1>Make an account</h1>
            <p><label>Name <input name="name" autocomplete="name" required value={name} onInput={|e| name = e.target.value} /></label></p>
            <p><label>Email <input name="email" type="email" autocomplete="username" required value={email} onInput={|e| email = e.target.value} /></label></p>
            <p><label>Password <input name="password" type="password" autocomplete="new-password" minlength="8" required value={password} onInput={|e| password = e.target.value} /></label></p>
            <button type="submit">Make the account</button>
            <p role="alert">{problem}</p>
            <p>There is one already? <a href="/login">Sign in</a></p>
        </form>
    );
}
"#;

const SIGN_OUT: &str = r#"use crate::bootstrap::auth;

pub fn sign_out(req: &Request) {
    auth().sign_out(req);
}

pub fn SignOut() -> Node {
    return (<button type="button" onClick={|| { sign_out(); load_page("/login"); }}>Sign out</button>);
}
"#;

/// (`{more}`: what the saas app has besides)
const DASHBOARD: &str = r#"use crate::bootstrap::auth;

#[route("GET", "/dashboard")]
#[auth(redirect = "/login")]
pub fn Dashboard(req: &Request) -> Node {
    Page::title("Dashboard");
    let name = auth().user(req).map(|u| u.name).unwrap_or_default();
    return (
        <section>
            <h1>Hello, {name}</h1>
            <p>Only who signed in sees this page.</p>{more}
            <SignOut />
        </section>
    );
}
"#;

const PROJECTS: &str = r#"use crate::bootstrap::db;

#[derive(Clone)]
pub struct Project {
    pub id: i64,
    pub name: String,
}

// (No browser can call this one: only the page and the functions below do)
fn projects_of(req: &Request) -> Result<Vec<Project>, RpcError> {
    Ok(db().select("SELECT id, name FROM projects WHERE user_id = ? ORDER BY id DESC LIMIT 200", &[own_id(req)?.into()])?)
}

/// Who asks: each function keeps to their rows.
fn own_id(req: &Request) -> Result<&str, RpcError> {
    req.user_id.as_deref().ok_or_else(|| RpcError::unauthorized("Please sign in"))
}

// Each function that a handler calls says for itself who may call it: the page's own #[auth] isn't about them
#[auth]
#[rate_limit(max = 30, decay = 60)]
pub fn add_project(name: &str, req: &Request) -> Result<Vec<Project>, RpcError> {
    let name = name.trim();
    if name.is_empty() || name.chars().count() > 255 {
        return Err(RpcError::new(422, "Give a name of 255 letters at most"));
    }
    db().execute("INSERT INTO projects (user_id, name) VALUES (?, ?)", &[own_id(req)?.into(), name.into()])?;
    projects_of(req)
}

#[auth]
pub fn remove_project(id: i64, req: &Request) -> Result<Vec<Project>, RpcError> {
    db().execute("DELETE FROM projects WHERE id = ? AND user_id = ?", &[id.into(), own_id(req)?.into()])?;
    projects_of(req)
}

#[route("GET", "/projects")]
#[auth(redirect = "/login")]
pub fn ProjectsPage(req: &Request) -> Result<Node, RpcError> {
    Page::title("Projects");
    let own = projects_of(req)?;
    return Ok(<ProjectList first={&own} />);
}

pub fn ProjectList(first: &[Project]) -> Node {
    let mut projects: Vec<Project> = state(first.to_vec());
    let mut name = state("");
    let mut problem = state("");
    return (
        <section>
            <h1>Projects</h1>
            <form onSubmit={|e| {
                e.prevent_default();
                match add_project(name) {
                    Ok(all) => { projects = all; name = ""; problem = ""; }
                    Err(e) => problem = e,
                }
            }}>
                <input name="name" aria-label="Name" placeholder="Name" required value={name} onInput={|e| name = e.target.value} />
                <button type="submit">Add</button>
            </form>
            <p role="alert">{problem}</p>
            <ul>{projects.iter().map(|p| (
                <li key={p.id}>{p.name} <button type="button" onClick={|| match remove_project(p.id) { Ok(all) => projects = all, Err(e) => problem = e }}>Delete</button></li>
            ))}</ul>
            <p><a href="/dashboard">Dashboard</a></p>
        </section>
    );
}
"#;

const SETTINGS: &str = r#"use crate::bootstrap::{auth, db};

#[auth]
#[rate_limit(max = 30, decay = 60)]
pub fn save_name(name: &str, req: &Request) -> Result<(), RpcError> {
    let id = req.user_id.as_deref().ok_or_else(|| RpcError::unauthorized("Please sign in"))?;
    let name = name.trim();
    if name.is_empty() || name.chars().count() > 80 {
        return Err(RpcError::new(422, "Give a name of 80 letters at most"));
    }
    db().execute("UPDATE users SET name = ? WHERE id = ?", &[name.into(), id.into()])?;
    Ok(())
}

#[route("GET", "/settings")]
#[auth(redirect = "/login")]
pub fn SettingsPage(req: &Request) -> Node {
    Page::title("Settings");
    let (name, email) = auth().user(req).map(|u| (u.name, u.email)).unwrap_or_default();
    return (
        <section>
            <h1>Settings</h1>
            <p>{email}</p>
            <NameForm first={&name} />
            <p><a href="/dashboard">Dashboard</a> <SignOut /></p>
        </section>
    );
}

pub fn NameForm(first: &str) -> Node {
    let mut name = state(first.to_string());
    let mut said = state("");
    return (
        <form onSubmit={|e| {
            e.prevent_default();
            match save_name(&name) { Ok(_) => said = "Saved", Err(e) => said = e }
        }}>
            <p><label>Name <input name="name" autocomplete="name" required value={name} onInput={|e| name = e.target.value} /></label></p>
            <button type="submit">Save</button>
            <p role="status">{said}</p>
        </form>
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

const USAGE: &str = "lynrs new <dir> [--minimal|--api|--saas] [--ext=lynrs|lrs] [--force]";

pub(super) fn new_app(args: &[String], secret: std::io::Result<String>, out: &mut dyn Write) -> u8 {
    let dir = first_positional(args, "");
    if dir.is_empty() {
        let _ = writeln!(out, "Usage: {}", USAGE);
        return 1;
    }
    let asked = args.iter().any(|a| a == "--ext" || a.starts_with("--ext=")).then(|| flag_value(args, "--ext").unwrap_or(""));
    let Some(extension) = asked.map_or(Some(source_file::EXTENSIONS[0]), source_file::extension) else {
        let _ = writeln!(out, "[lynrs] Unknown extension '{}': Lyn's source files end in .{}", asked.unwrap_or(""), source_file::EXTENSIONS.join(" or ."));
        return 1;
    };
    let given: Vec<&str> = ["--default", "--minimal", "--api", "--saas"].into_iter().filter(|p| has_flag(args, p)).collect();
    let preset = match given.as_slice() {
        [] | ["--default"] => "fullstack",
        [one] => &one[2..],
        many => {
            let _ = writeln!(out, "Choose one of {}", many.join(", "));
            return 1;
        }
    };
    let root = Path::new(dir);
    // (a repository that was just made, and what a Mac's Finder leaves, are fine)
    let mine = |e: std::fs::DirEntry| e.file_name() != ".git" && e.file_name() != ".DS_Store";
    if !has_flag(args, "--force") && std::fs::read_dir(root).is_ok_and(|d| d.flatten().any(mine)) {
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
        (BOOT, match preset { "minimal" => SETUP_WITHOUT_DATABASE, "api" => SETUP, _ => SETUP_WITH_ACCOUNTS }.into()),
        ("public/style.css", STYLE.into()),
        ("ui/pages/layout.lynrs", LAYOUT.replace("{title}", &quoted)),
        ("ui/pages/not_found.lynrs", NOT_FOUND.into()),
        ("ui/components/counter.lynrs", COUNTER.into()),
    ];
    match preset {
        "minimal" => files.extend([("ui/pages/index.lynrs", INDEX_MINIMAL.into()), ("database/migrations/.gitkeep", String::new())]),
        "api" => files.extend([
            ("ui/pages/index.lynrs", INDEX_API.replace("{title}", &title)),
            ("ui/api/items.lynrs", ITEMS.into()),
            ("database/migrations/001_create_items.sql", ITEMS_TABLE.into()),
        ]),
        _ => {
            let saas = preset == "saas";
            let more = if saas { "\n            <p><a href=\"/projects\">Projects</a> <a href=\"/settings\">Settings</a></p>" } else { "" };
            files.extend([
                ("ui/pages/index.lynrs", if saas { INDEX_SAAS.replace("{title}", &title) } else { INDEX.into() }),
                ("ui/pages/login.lynrs", LOGIN.into()),
                ("ui/pages/register.lynrs", REGISTER.into()),
                ("ui/pages/dashboard.lynrs", DASHBOARD.replace("{more}", more)),
                ("ui/components/sign_out.lynrs", SIGN_OUT.into()),
                ("database/migrations/001_create_users.sql", USERS_TABLE.into()),
            ]);
            if saas {
                files.extend([
                    ("ui/pages/projects.lynrs", PROJECTS.into()),
                    ("ui/pages/settings.lynrs", SETTINGS.into()),
                    ("database/migrations/002_create_projects.sql", PROJECTS_TABLE.into()),
                ]);
            }
        }
    }
    let mut written = Vec::new();
    for (name, text) in &files {
        // (with --force, a file that is there with the other extension is the one to replace)
        let path = if source_file::is(name) { source_file::target(root, source_file::bare(name), extension) } else { root.join(name) };
        // (.env has the app's secret in it)
        if let Err(e) = if *name == ".env" { write_private(&path, text) } else { write_new(&path, text, true) } {
            let _ = writeln!(out, "[lynrs] {}", e);
            return 1;
        }
        written.push(path.strip_prefix(root).unwrap_or(&path).to_string_lossy().replace('\\', "/"));
    }
    let _ = writeln!(out, "Created {} ({}) in {}:", title, preset, dir);
    for name in &written {
        let _ = writeln!(out, "  + {}", name);
    }
    let _ = writeln!(out, "\nNext:");
    if dir != "." {
        // (`cd` takes a name that begins with - for an option)
        let _ = writeln!(out, "  cd {}", as_a_word(&if dir.starts_with('-') { format!("./{}", dir) } else { dir.to_string() }));
    }
    let _ = writeln!(out, "  {} serve\nThen open http://127.0.0.1:8080, and Studio at http://127.0.0.1:8080/_lyn/studio", lynrs());
    0
}
