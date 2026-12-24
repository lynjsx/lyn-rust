# Getting Started

Lyn Rust lets you write pages, browser interactions and server functions in one `.lynrs` file. A component is a Rust function that
returns markup. The server renders it to HTML; the parts that react to state are compiled to a small piece of JavaScript. Your app
becomes one native program.

## Requirements

You need **Rust 1.85 or newer**, a linker, and SQLite's files for programs:

```bash
# Ubuntu, Debian (their own Rust may be older than 1.85, so it comes from rustup)
sudo apt install -y git curl build-essential libsqlite3-dev
curl --proto '=https' --tlsv1.2 -sSf https://sh.rustup.rs | sh -s -- -y && . "$HOME/.cargo/env"

# macOS, which has SQLite
xcode-select --install
curl --proto '=https' --tlsv1.2 -sSf https://sh.rustup.rs | sh -s -- -y && . "$HOME/.cargo/env"
```

An app without a database can [do without SQLite](building-and-deploying.md#without-sqlite). Node.js is only for work on Lyn Rust itself. Apps don't need it.

## Install

The crate isn't on crates.io. Clone the repository and install its command, `lynrs`:

```bash
git clone https://github.com/lynjsx/lyn-rust
cargo install --path lyn-rust
lynrs version
# lynrs v0.6.0 (Lyn-Rust)
```

Keep the clone: `lynrs` compiles your app together with the framework's sources. It looks for them where it was built. When you move the
folder, set `LYN_RUST_ROOT` to the new place, or you see
`lynrs builds an app with the sources of lyn-rust, and could not find them: set LYN_RUST_ROOT to a checkout`.

## Make an app

```bash
lynrs new hello
# Created Hello (fullstack) in hello:
#   + lyn.json
#   + .env ...
#
# Next:
#   cd hello
#   lynrs serve
# Then open http://127.0.0.1:8080, and Studio at http://127.0.0.1:8080/_lyn/studio
cd hello
lynrs serve
# [lynrs] building . (the first build compiles lyn-rust too)
# Lyn-Rust (development) on http://127.0.0.1:8080
#   Studio: http://127.0.0.1:8080/_lyn/studio
#   Admin:  http://127.0.0.1:8080/_lyn/admin
```

The first build takes ten seconds or more. Later ones compile your app only, and take a second or two. Leave `lynrs serve` running: it
builds again when you save a file, and the open page updates itself ([Hot Reloading](hot-reloading.md)).

The app has `/register`, `/login` and, for who is signed in, `/dashboard`: they are pages in `ui/pages`, to change as you like. `lynrs new hello --minimal` leaves
accounts and the database out; `--api` and `--saas` are the [other starters](project-structure.md#what-lynrs-new-writes).

To serve another folder, or on another port: `lynrs serve ../shop --port 3000`.

## The first page

`ui/pages/index.lynrs` is the page `/`. Replace it with this one:

```rust
// ui/pages/index.lynrs
pub fn greet(name: &str) -> String {
    let name = name.trim();
    if name.is_empty() { "Hello from the server".to_string() } else { format!("Hello, {name}") }
}

pub fn Index() -> Node {
    Page::title("Hello");
    let mut name = state("");
    let mut reply = state("");
    let mut count = state(0);

    return (
        <main>
            <h1>Hello</h1>
            <p>Clicked {count} times</p>
            <button onClick={|| count += 1}>Add one</button>

            <input value={name} placeholder="Your name" onInput={|e| name = e.target.value} />
            <button onClick={|| reply = greet(name)}>Greet</button>
            <p>{reply}</p>
        </main>
    );
}
```

Save it and look at the page again. What happens here:

- `Index` starts with a capital and returns `Node`, so it is a **component**. A file in `ui/pages` with one component is a page.
- `state(0)` makes a value that lives in the browser. Changing it in an event handler updates the markup that uses it.
- `greet` is a plain Rust function, which stays on the server. A handler that calls it makes an HTTP request (`POST /_lyn/rpc`) and
  waits for the answer. There is no `await` to write.
- `Add one` makes no request at all.

A page for a table of the database, with a form, is one command: `lynrs make:crud Tea --fields=name:string,price:float`, and then `lynrs migrate`. It says
[who may open it](cli.md#make), and how to get in.

The `{` `}` around markup values, the parentheses around markup and `onClick` are Lyn's. Everything else is Rust, compiled by `rustc`, and
you need no `use` for `Node`, `state`, `Page` and [the rest of the prelude](#names-you-have-without-use).

## When it doesn't compile

A mistake is shown at its line of the `.lynrs` file, in the terminal and on the open page. The last build keeps running meanwhile:

```text
ui/pages/index.lynrs:17:41: [LYNRS012] error: `count` is a whole number, and this is a string: parse_int(...) reads one
```

```text
ui/pages/index.lynrs:3: error[E0425]: cannot find value `nam` in this scope
    let name = nam.trim();
  help: a local variable with a similar name exists: name
```

Codes that start with `LYNRS` come from Lyn and are listed in [Components](components.md#error-codes). Others are `rustc`'s own:
`rustc --explain E0425` tells more.

## Project layout

```text
hello/
  lyn.json            configuration
  .env                secrets and settings of this machine (don't commit it)
  app/boot.rs         runs once when the app starts: the setup file
  public/             files served as they are: /style.css is public/style.css
  database/
    app.sqlite        the database, made at the first use (don't commit it)
    migrations/       SQL files that change it
  ui/
    components/       components
    pages/            one file per page
    actions/          server functions and types (any folder name will do)
```

It is the layout of every Lyn port: [Project Structure](project-structure.md) has the details, and how to move an older project to it. Every `.lynrs` file under `ui/` belongs to the app, whatever its folder. `pub` functions, structs, enums and constants in one can be used in
all the others without a `use`. Their names must therefore be unique: two components of one name are the error `LYNRS010`, `Index is also in
ui/pages/index.lynrs: pages and browsers name functions without their file, so give one another name`. Functions without `pub` are the
file's own.

## Configuration: lyn.json

| Key | Default | Meaning |
| --- | --- | --- |
| `name` | none | The app's name, for the [Admin Console](admin.md) and pages without a title. Without it `APP_NAME` counts, and then the folder's name |
| `sources` | `{"ui": ""}` | Folders with `.lynrs` or `.lrs` files. Only the names on the left count |
| `pages`, `components` | `ui/pages`, `ui/components` | The folder whose files are pages; the one where new components go |
| `extension` | `lynrs` | How new source files end: `lynrs` or `lrs`. [Both work](project-structure.md#file-extensions) |
| `public` | `public` | Folder with static files |
| `navigation` | `spa` | `spa`: links swap the page in place. `mpa`: they load it normally. See [Navigation](pages.md#navigation) |
| `bootstrap` | none | A Rust file with `pub fn setup(...)`: `app/boot.rs` |
| `database` | `database/app.sqlite` | The app's [database](database.md) |
| `migrations` | `database/migrations` | Folder with [migrations](database.md#migrations) |
| `port` | 8080 | Where the app listens |
| `cache` | `.lyn-cache` | Folder for generated code and builds. Don't commit it |

[Project Structure](project-structure.md#lynjson) says more about each.

A key with a wrong value is named, and its default is used. A file that isn't valid JSON is an error, `lyn.json:2:26: this isn't valid JSON: there must be no comma before }`, and so is a wrong `sources` or `bootstrap`: the
built app doesn't start with one either. Without a `lyn.json`, the defaults count.

## The setup file

Connections, users, jobs and middleware are set up in one Rust file, which runs before the first request. The one that `lynrs new` wrote opens the database, runs the migrations and has `auth()`, which the
sign-in pages use: keep that, and add what you need. A small one of its own looks like this:

```rust
// app/boot.rs
use std::sync::OnceLock;
use lyn::db::Connection;
use lyn::Setup;

pub mod prices; // see "More Rust files" below

static DB: OnceLock<Connection> = OnceLock::new();

/// The app's database.
pub fn db() -> &'static Connection {
    DB.get().expect("setup() opens the database")
}

pub fn setup(s: &mut Setup) -> Result<(), String> {
    let db = s.open_db()?; // database/app.sqlite, or the file that lyn.json or DB_PATH names
    db.exec("CREATE TABLE IF NOT EXISTS visits (id INTEGER PRIMARY KEY, page TEXT NOT NULL)")?;
    let _ = DB.set(db);
    Ok(())
}
```

`lyn.json` names it: `"bootstrap": "app/boot.rs"`. An `Err` stops the start: `[lyn] the app doesn't start: ...`.

`.lynrs` files reach what is in it through `crate::bootstrap`, whatever the file is called:

```rust
// ui/pages/visits.lynrs
use crate::bootstrap::db;

pub fn Visits() -> Node {
    let _ = db().execute("INSERT INTO visits (page) VALUES (?)", &["visits".into()]);
    let n = db().scalar_int("SELECT COUNT(*) FROM visits", &[]).unwrap_or(0);
    return (<p>Visit number {n}</p>);
}
```

What `s` has:

| | |
| --- | --- |
| `s.user(\|req\| ...)` | Says who is asking: [Auth](auth-and-middleware.md#who-is-asking) |
| `s.ability(\|req, name\| ...)` | Answers `#[auth("name")]` |
| `s.permissions` | Roles and [permissions](auth-and-middleware.md#permissions) |
| `s.app` | Middleware, CORS, more routes, upload size: [Middleware](auth-and-middleware.md#middleware) |
| `s.live` | [Live](live.md) channels |
| `s.env` | Variables of the process and of `.env` |
| `s.production` | Whether this is [production](building-and-deploying.md#what-production-mode-changes) |
| `s.open_db()`, `s.migrate()` | Opens the app's [database](database.md); runs its migrations |
| `s.open_queue()`, `s.schedule` | [Jobs and tasks](queue-and-schedule.md) |
| `s.admins(\|req\| ...)`, `s.admin_ability(...)`, `s.admin_login(...)`, `s.users(...)` | Who may use the [admin console](admin.md#signing-in) |
| `s.dir()` | The app's folder |
| `s.db`, `s.queue` | Give Studio a database and a job queue that you opened yourself |

## More Rust files

Keep code without markup in plain `.rs` files, next to the setup file, which declares them as modules (`pub mod prices;`, above):

```rust
// app/prices.rs
pub fn money(cents: i64) -> String {
    format!("${}.{:02}", cents / 100, cents % 100)
}
```

```rust
// ui/pages/shop.lynrs
use crate::bootstrap::prices::money;

pub fn Shop() -> Node {
    return (<p>Tea: {money(450)}</p>);
}
```

`lynrs serve` watches these files too.
Other crates can't be added (see [Limits](limits.md#crates)).

## Environment variables

`.env` in the app's folder is read at the start. A variable that the process already has wins over the file.

```text
APP_ENV=development
APP_KEY=6f1c…64 hex characters…
SHOP_CURRENCY="EUR"
```

```rust
// in setup()
let secret = s.env.app_key();                          // Option<String>: APP_KEY
let currency = s.env.get_or("SHOP_CURRENCY", "USD");
let beta = s.env.get_bool("SHOP_BETA", false);         // 1, true, yes and on are true
println!("{} {currency} {beta}", secret.is_some());
```

`.env` isn't copied into the process, so `std::env::var` doesn't see what is in it. Read what you need in `setup()` and keep it in a static.
Lines may start with `export`, values may be quoted, `#` after a space or a closing quote starts a comment, and `${NAME}` and `${NAME:-default}` are replaced.
An app doesn't start with a `.env` that is there and can't be read (`.env: can't be read: Permission denied`): it could say that this is production.

| Variable | Used for |
| --- | --- |
| `APP_ENV` (or `LYN_ENV`, which counts first) | `production` or `prod` turns on [production mode](building-and-deploying.md#what-production-mode-changes); `development`, `dev`, `local`, `test` and `testing` are development. Any other name, such as `staging`, counts as production, and the terminal says so. Without one, or with an empty one, it is development with `lynrs`, and production in a program that `lynrs build` made |
| `APP_KEY` | Must be there in production, with at least 32 bytes. `lynrs new` makes one. Your code signs sessions, tokens and links with it. Its older name `APP_SECRET` works too |
| `APP_NAME` | The same as `name` in `lyn.json`, which counts first |
| `APP_HOST`, `APP_PORT` | Where a built app listens. `lynrs serve` uses `APP_PORT` too. It counts before `port` in `lyn.json` |
| `DB_PATH` | The file of the app's [database](database.md), for `s.open_db()` and `lynrs migrate`. `sqlite:` or `file:` may be in front of it; the address of another kind of database is refused. Without it, `database` in `lyn.json` |
| `LYN_CA_FILE` | A file with certificates (PEM) of your own authority, trusted besides the system's for [connections to other servers](endpoints.md#calling-other-services) |
| `SESSION_SECURE_COOKIE` | `false` lets [signing in](auth-and-middleware.md#sign-in) work over plain HTTP in production, for a trial |
| `LYN_SERVICE`, `LYN_SPLIT_SERVICES`, `INTERNAL_SERVICE_KEY` | [Microservices](microservices.md#on-a-server) |
| `LYN_TRUSTED_PROXIES` | Whose word is taken for the [visitor's address](building-and-deploying.md#https-and-the-proxy) |
| `LYN_ADMIN_PASSWORD`, `LYN_ADMIN_PASSWORD_HASH`, `LYN_ADMIN_EMAIL`, `LYN_ADMIN_HOSTS` | [Admin console](admin.md#signing-in) |
| `LYN_STUDIO_HOSTS` | [Studio](studio.md#who-can-open-it) |
| `LYN_RUST_ROOT` | Where `lynrs` finds the framework's sources. From the process only |

## Names you have without `use`

`.lynrs` files have these at hand, besides Rust's own prelude:

- for components: `Node`, `Page`, `state`, `context`, `live`, `call`, `cx`, `is_allowed`
- for the server: `Request`, `Response`, `RpcError`, `UploadedFile`, `Json`, `publish`, `ToJson`, `FromJson`
- helpers that work on the server and in handlers: `map`, `filter`, `max`, `min`, `len`, `parse_int`, `parse_float`, `number_format`, `ucfirst`,
  `url_encode`

Everything else is in the crate `lyn`: `use lyn::db::Connection;`, `use lyn::validation::validate;`.

## Checking the code

```bash
lynrs check
# OK: checked 2 source file(s), 0 problems.
```

`lynrs check` finds mistakes in markup and code the browser can't run, in a moment. With `--full` it has `rustc` look too, for
wrong types and the like, as `lynrs serve` and `lynrs build` do. See [checks for CI](cli.md#checking-in-ci).

## Next

- [Components](components.md): state, handlers, server functions
- [Pages](pages.md): URLs, layouts, navigation
- [Snippets](snippets.md): short recipes to copy
- [Building and Deploying](building-and-deploying.md)
- [Limits](limits.md): what this version doesn't do
