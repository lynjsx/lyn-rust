# Lyn Rust (`.lynrs`)

Write a web app in Rust: pages, the parts that react in the browser, and server functions, together in `.lynrs` files. The server renders HTML. Event handlers are translated to JavaScript, and a handler that calls
a server function makes the HTTP request for you. An app becomes one native program, with no crates besides Lyn and no Node.js.

**[Lyn Rust on lynjsx.com](https://lynjsx.com/rust)** · [Guides](https://lynjsx.com/rust/docs) · [Live demos](https://lynjsx.com/rust/demo)

**Version 0.6.1 is a preview.** Read [Limits](docs/limits.md) and [Security](docs/security.md#check-these-first) before you put an app online.

Lyn Rust belongs to the [LynJSX](https://lynjsx.com) family, with the same ideas for other languages.

## An example

```rust
// app/boot.rs
use std::sync::OnceLock;
use lyn::db::Connection;

static DB: OnceLock<Connection> = OnceLock::new();

pub fn db() -> &'static Connection {
    DB.get().expect("setup() opens the database")
}

pub fn setup(s: &mut lyn::Setup) -> Result<(), String> {
    let db = s.open_db()?;
    db.exec("CREATE TABLE IF NOT EXISTS notes (id INTEGER PRIMARY KEY, body TEXT NOT NULL)")?;
    s.live.watch(&db, "notes", "notes");
    let _ = DB.set(db);
    Ok(())
}
```

```rust
// ui/pages/index.lynrs
use crate::bootstrap::db;

#[derive(Clone)]
pub struct Note {
    pub id: i64,
    pub body: String,
}

pub fn list_notes() -> Vec<Note> {
    db().select("SELECT id, body FROM notes ORDER BY id DESC LIMIT 50", &[]).unwrap_or_default()
}

#[rate_limit(max = 20, decay = 60)]
pub fn add_note(body: &str) -> Result<Vec<Note>, RpcError> {
    let body = body.trim();
    if body.len() < 2 { return Err(RpcError::bad_request("Write a little more")); }
    db().execute("INSERT INTO notes (body) VALUES (?)", &[body.into()])?;
    Ok(list_notes())
}

pub fn Index() -> Node {
    Page::title("Notes");
    let mut notes: Vec<Note> = live("notes", list_notes());
    let mut draft = state("");
    let mut error = state("");

    return (
        <main>
            <h1>Notes</h1>
            <form onSubmit={|e| {
                e.prevent_default();
                match add_note(draft) {
                    Ok(list) => { notes = list; draft = ""; error = ""; }
                    Err(e) => error = e,
                }
            }}>
                <input value={draft} onInput={|e| draft = e.target.value} />
                <button disabled={draft.trim().is_empty()}>Add</button>
            </form>
            <p class="error">{error}</p>
            <ul>{notes.iter().map(|n| <li key={n.id}>{n.body}</li>)}</ul>
        </main>
    );
}
```

```json
{ "name": "Notes", "bootstrap": "app/boot.rs" }
```

- `list_notes` and `add_note` are plain Rust on the server. The handler calls `add_note` as if it were local.
- `live(...)` asks again when the table changes, so a note added in one window shows up in the others.
- The page works as HTML before any script runs, and a page without state or handlers brings no script in production.
- Code that the browser can't run is an error when you build, at its line of the `.lynrs` file.
- Source files end in `.lynrs` or `.lrs`, [as you like](docs/project-structure.md#file-extensions) (`lynrs new app --ext=lrs`).

## Quickstart

You need **Rust 1.85 or newer**, a linker, and SQLite's files for programs:

```bash
# Ubuntu, Debian (their own Rust may be older than 1.85, so it comes from rustup)
sudo apt install -y git curl build-essential libsqlite3-dev
curl --proto '=https' --tlsv1.2 -sSf https://sh.rustup.rs | sh -s -- -y && . "$HOME/.cargo/env"

# macOS, which has SQLite
xcode-select --install
curl --proto '=https' --tlsv1.2 -sSf https://sh.rustup.rs | sh -s -- -y && . "$HOME/.cargo/env"
```

```bash
git clone https://github.com/lynjsx/lyn-rust
cargo install --path lyn-rust      # the command lynrs; keep the clone, apps are compiled with it

lynrs new hello                    # pages, sign-up and sign-in, a database
cd hello
lynrs serve                        # http://127.0.0.1:8080, built again when you save
```

Then, in the app's folder:

```bash
lynrs make:crud Tea --fields=name:string,price:float
lynrs migrate                      # the page is /tea; the command says who may open it, and how
lynrs build                        # one optimized program: dist/app
```

`--minimal` makes an app without accounts and database, `--api` one with JSON endpoints, and `--saas` one with projects and settings for each account.

[Getting Started](docs/getting-started.md) goes on from here.

## What is in it

| Part | | Guide |
| --- | --- | --- |
| Components | `state()`, derived values, `if` and `match` that follow state, `context()`, requests and uploads with `call()` | [Components](docs/components.md) |
| Pages | Files as URLs, parameters, layouts, titles, 404, navigation in place | [Pages](docs/pages.md) |
| Server functions | Called from handlers, with checked arguments, `#[auth]`, `#[permission]` and `#[rate_limit]` | [Components](docs/components.md#server-functions) |
| Endpoints | `#[route]`, uploads, `validate`, CORS | [Endpoints](docs/endpoints.md) |
| Database | SQLite without a crate: queries, transactions, migrations, models | [Database](docs/database.md) |
| Auth | Passwords, sessions, tokens, roles, permissions in markup: `<button permission="tasks.delete">`, `is_allowed("...")` | [Auth](docs/auth-and-middleware.md) |
| Live updates | `live()` and `publish()` | [Live Updates](docs/live.md) |
| Background work | Jobs with progress and retries, tasks at set times | [Jobs](docs/queue-and-schedule.md) |
| Storage, mail, cache | Local disk and S3, mail servers and services, memory, files and Redis, over the system's TLS | [Storage](docs/uploads-and-storage.md), [Mail](docs/mail.md), [Cache](docs/cache.md) |
| Admin console | `/_lyn/admin`: functions marked `#[admin]`, roles and Permission Objects | [Admin Console](docs/admin.md) |
| Tools | Reloading that keeps state, tests beside the code, a language server, Studio, one program for production | [Hot Reloading](docs/hot-reloading.md), [Testing](docs/testing.md), [Editors](docs/editors.md), [Studio](docs/studio.md), [Deploying](docs/building-and-deploying.md) |

## Documentation

- Start: [Getting Started](docs/getting-started.md), [Project Structure](docs/project-structure.md), [Snippets](docs/snippets.md), [Command Line](docs/cli.md)
- Pages and components: [Components](docs/components.md), [Pages, Layouts and Navigation](docs/pages.md), [Shared Context](docs/context.md), [Rust in the Browser](docs/browser-stdlib.md),
  [UI Components](docs/ui-components.md)
- Server: [JSON Endpoints and Validation](docs/endpoints.md), [Database](docs/database.md), [Cache](docs/cache.md), [Uploads and Storage](docs/uploads-and-storage.md), [Mail](docs/mail.md),
  [Auth, Permissions and Middleware](docs/auth-and-middleware.md), [Admin Console](docs/admin.md), [Security](docs/security.md)
- Live and background: [Live Updates](docs/live.md), [Jobs and Schedules](docs/queue-and-schedule.md), [Microservices](docs/microservices.md)
- Working with it: [Hot Reloading](docs/hot-reloading.md), [Lyn Studio](docs/studio.md), [Editors](docs/editors.md), [Testing](docs/testing.md),
  [Building and Deploying](docs/building-and-deploying.md), [Limits](docs/limits.md), [Benchmark](docs/laravel-benchmark.md)

For AI assistants there is [llms.txt](llms.txt).

## Working on Lyn Rust

```bash
cargo test                   # needs node for the checks of browser code
cargo test --test docs       # compiles the code in the README, llms.txt and the guides
node tests/coverage.mjs      # how many lines of src/ the tests run, also inside the apps that they start
npm ci && npm run build      # after a change in runtime/: writes runtime/dist
```

`lynrs` turns each `.lynrs` file into a `.rs` file with the same line numbers, in `.lyn-cache/app`, and builds them with Cargo as one program. `src/native` has the translation and what it runs on; `tests/native_app` is an
app that uses all of it.

The apps in `examples/` are apps like yours: a shop (`site`), a task board (`taskboard`), a Kanban board (`kanban`), a shift plan (`roster`) and a cooperative (`coop`). `lynrs serve examples/kanban` runs one.

Report security problems as [SECURITY.md](SECURITY.md) says. Lyn Rust is MIT licensed.
