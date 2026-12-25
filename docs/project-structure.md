# Project Structure and lyn.json

Every Lyn port (PHP, Go, Python, Ruby, and the rest) uses the same project layout and the same `lyn.json` keys, so a Lyn app looks the same whatever language runs it. This page is the same in every port; only the
code entry differs. In Lyn Rust it is `app/boot.rs`, and the source folders have no namespace: Rust has none to give them.

## The layout

`lynrs new my-app` creates:

```text
my-app/
├── lyn.json              the project's settings (below)
├── .env                  APP_NAME, APP_ENV, APP_KEY (random); never committed
├── .gitignore            .env, the cache, database/*.sqlite, dist/
├── ui/
│   ├── pages/            pages: ui/pages/index.lynrs is /, ui/pages/layout.lynrs wraps them
│   └── components/       components the pages use
├── public/               static files (images, CSS, favicon), served as they are
├── database/
│   ├── app.sqlite        the default SQLite database (created on first use, not committed)
│   └── migrations/       migrations, run in file-name order
├── app/                  server code in Rust, with the bootstrap: app/boot.rs
└── tests/                optional: Rust tests stand beside the code, see testing.md
```

There is no `Cargo.toml`: `lynrs` writes one, with the Rust made of your files, to `.lyn-cache/app`, and builds the app there.

Other folders under `ui/` are yours: `ui/api/` for JSON endpoints, `ui/admin/` for functions of the [Admin Console](admin.md), `ui/billing/` for a team's feature. Every `.lynrs` or `.lrs` file under a source folder belongs to the
project. Rust code without markup stands in `.rs` files beside `app/boot.rs`: [More Rust files](getting-started.md#more-rust-files).

## lyn.json

```json
{
  "name": "My App",
  "sources": { "ui": "" },
  "pages": "ui/pages",
  "components": "ui/components",
  "extension": "lynrs",
  "public": "public",
  "cache": ".lyn-cache",
  "navigation": "spa",
  "bootstrap": "app/boot.rs",
  "database": "database/app.sqlite",
  "migrations": "database/migrations",
  "port": 8080
}
```

Every key may be left out; the default is used then. `lynrs new` writes them all so they are easy to find and change. Paths are relative to the folder lyn.json is in.

| Key | Meaning | Default |
| --- | --- | --- |
| `name` | The app's name: the Admin Console's title (`<name> Admin`), and the title of pages that don't call `Page::title()` | `APP_NAME` in `.env`, or none (`Lyn Admin`) |
| `sources` | The source folders. What each one maps to isn't used in Rust, so `{"ui": ""}` and the list `["ui"]` mean the same | `{"ui": ""}` |
| `pages` | The pages folder: each file in it is a page, [at the address of its name](pages.md). `false` for none: only `#[route]` makes a page or an endpoint then | `ui/pages` |
| `components` | The components folder: where `lynrs make`, `lynrs ui:add`, Studio's UI kit and the generators put components | `ui/components` |
| `extension` | `"lynrs"` or `"lrs"`: what the generators name new source files. Both are read, whatever stands here: [File extensions](#file-extensions) | `"lynrs"` |
| `public` | Static files, served as they are (never dotfiles) | `public` |
| `cache` | The Rust made of your files, and its builds. Don't commit it. Give it a folder of its own: [`lynrs clear`](cli.md#compile-cache-and-clear) refuses one that holds the app's files | `.lyn-cache` |
| `navigation` | `"spa"`: links load the next page in the background and keep shared layouts alive; `"mpa"`: every link loads a whole page. See [Navigation](pages.md#navigation) | `"spa"` |
| `bootstrap` | The code that runs before the app serves: the database, users, jobs, middleware. A Rust file with `pub fn setup(...)`: [The setup file](getting-started.md#the-setup-file) | none |
| `database` | The SQLite database that `s.open_db()` opens, and that `lynrs migrate` and Studio use. `DB_PATH` in the environment or `.env` can name another one | `database/app.sqlite` |
| `migrations` | The migrations folder: `lynrs migrate`, `lynrs make:migration`, `s.migrate()`, Studio's Migrations tab | `database/migrations` |
| `port` | The port of `lynrs serve` and of the built app, unless `--port` or `APP_PORT` is given | `8080` |

A key with a wrong value is named once on the command line (or in the log of a built app), with its place, and its default is used: the other keys still count.
`lynrs check`, `lynrs cache` and `lynrs build` fail until it is right: `lyn.json:3:3: "port" must be a number from 1 to 65535`. A file that isn't JSON (`lyn.json:2:26: this isn't valid JSON: there must be no comma before }`), and a wrong `sources` or
`bootstrap`, stop the app and every command: without its setup it would run without its sign-in and access rules. A misspelt `bootstrap` or `sources` counts as one. Other keys that Lyn doesn't know are ignored, and said.

`make`, `ui:add`, `make:crud` and `make:migration` write in these folders, and refuse one outside the project.

## The code entry: app/boot.rs

```rust
// app/boot.rs
use std::sync::OnceLock;

use lyn::Setup;
use lyn::db::Connection;

static DB: OnceLock<Connection> = OnceLock::new();

pub fn db() -> &'static Connection {
    DB.get().expect("setup() opens the database")
}

pub fn setup(s: &mut Setup) -> Result<(), String> {
    let db = s.open_db()?;
    s.migrate()?;
    let _ = DB.set(db);
    Ok(())
}
```

`lynrs` writes the program that calls `setup` (its `main.rs` is in `.lyn-cache/app`), so there is no other entry. `.lynrs` files and tests reach what is in the file as `crate::bootstrap`, whatever its path:
`use crate::bootstrap::db;`. A module that it declares (`pub mod prices;`) is the file beside it, `app/prices.rs`.

## File extensions

A source file ends in `.lynrs` or in `.lrs`: `card.lynrs` and `card.lrs` are the same kind of file. Use the one you like, or both in one project; components, pages, layouts and hot reloading work across them. To switch,
rename the files: nothing in them changes, and addresses stay the same (`ui/pages/about.lrs` is still `/about`).

`"extension"` in lyn.json says which one the generators write (`lynrs make`, `make:crud`, `ui:add`, `ui:install`, Studio's UI kit), without the dot. `lynrs new my-app --ext=lrs` starts an app with it. A component
can't be in two files, so having both `card.lynrs` and `card.lrs` declare `Card` is an error that names both files; the generators refuse the file that is there, or with `--force` replace it, whichever extension it has.

Only these names count: `card.lrs.txt`, `card.LRS` and `card.lrs~` are no source files.

Every Lyn port has two extensions: its own `.lyn…` one, and `l` with the language's (`.lphp`, `.lpy`, `.lgo`).

## Folder names and case

The standard folders are lowercase: `ui/pages`, `ui/components`. A port may keep another case only where its language has a hard rule that requires it.

**Lyn Rust has no such rule; Rust prefers lowercase.** Files and modules are snake_case by convention, and so are the files that `lynrs new` writes: `index.lynrs`, `not_found.lynrs`, `counter.lynrs`. A component is used by its
function's name (`<Counter />`) from any file, whatever the file is called. A page's address comes from its file's name, in lowercase with `-` for `_`: `price_list.lynrs` is
`/price-list`.

## Compatibility

Projects made before this layout keep working unchanged:

- Every key that Lyn Rust read before means what it meant, and `setup.rs` in the project's folder works as long as `"bootstrap"` names it.
- What has another name now works too, and prints one line when the app starts, and with `lynrs check` and `lynrs migrate`:

| Before | Now | The line |
| --- | --- | --- |
| `"navigation": "ssr"` | `"mpa"` | `lyn.json: "navigation": "ssr" is now "mpa" (both work)` |
| `app.db`, when lyn.json names no database and there is no `database/app.sqlite` | `database/app.sqlite` | `app.db is now database/app.sqlite: move it there, or say "database": "app.db" in lyn.json` |
| `APP_SECRET` in `.env` | `APP_KEY` | `APP_SECRET is now APP_KEY in .env (both work)` |

- Other ports read their old keys and folders too, and print such a line.

`lynrs new` only writes the standard layout.

## What `lynrs new` writes

Every preset (`--minimal`, `--api`, `--saas`, and the default) writes the same base: `lyn.json` with every key above, `.env` with a random `APP_KEY`, `.gitignore`, `app/boot.rs`, `public/style.css`, `ui/pages/` (`layout`, `index`,
`not_found`), `ui/components/counter.lynrs` and `database/migrations/` (an empty folder gets a `.gitkeep`). The presets differ in what is in them:

| Preset | `ui/pages/index.lynrs` | `app/boot.rs` | Other |
| --- | --- | --- | --- |
| default | A field, a server function and the counter | Opens the database, runs the migrations, has accounts and the role `admin` | `/register`, `/login`, `/dashboard` for who is signed in, and a migration for the table `users` |
| `--saas` | The counter and links | The same | Besides, `/projects` and `/settings`: each account has its own, and a migration for the table `projects` |
| `--minimal` | The counter | No database. `lynrs make:crud` adds it | |
| `--api` | Links to the endpoints | Opens the database, runs the migrations | `ui/api/items.lynrs` (`GET` and `POST /api/items`, `/api/health`), and a migration for the table `items` |

With `--ext=lrs`, the source files end in `.lrs` instead: [File extensions](#file-extensions). The app's name comes from its folder: `lynrs new my-shop` names it "My Shop" in `lyn.json` and `.env`.

## Upgrading an existing project

### From v0.5.0

- **A program of `lynrs build` runs as in production** when neither `LYN_ENV` nor `APP_ENV` is set, there or in `.env`, and so needs an `APP_KEY`. It ran in development mode, with Studio open to programs on the same machine. `APP_ENV=development` brings that back for a trial.
- `lynrs` and built programs refuse options and commands that they don't have. Before, they were ignored: look at your scripts.
- A page with a guard sends who isn't signed in to `/login` when the app has that page. It answered 401 before. Server functions and endpoints still do, and a `redirect` of the guard's own counts first.
- `lynrs make cards/Offer` writes in `ui/components/cards/`, unless there is a folder `ui/cards`. It was always `ui/cards/`.
- New migrations are named by the time in UTC, `2026_12_24_231527_create_teas.sql`. Those with the older names stay valid and run before them.
- A page without a title in an app without a name has the folder's name. It was `Lyn`.
- `lynrs check`, `serve`, `migrate` and the generators say that there is no app where there is none, instead of making files there.

### Older versions

The layout, the old names and the database of v0.4.1 go on working. What an app may notice is under [Stricter than v0.4.1](#stricter-than-v041). To use the standard layout:

1. Move `setup.rs` to `app/boot.rs`, and the `.rs` files that it declares with `mod` too, to `app/`. Set `"bootstrap": "app/boot.rs"`. Nothing in the `.lynrs` files changes: they say `crate::bootstrap`.
2. Stop the app and move `app.db` to `database/app.sqlite`, with `app.db-wal` and `app.db-shm` if they are there (as `database/app.sqlite-wal` and `-shm`), or keep it and set `"database": "app.db"`. Add
   `database/*.sqlite` and `database/*.sqlite-*` to `.gitignore`.
3. Rename `APP_SECRET` to `APP_KEY` in `.env` and on the server, with the same value: a new one signs everybody out. In your own code, `s.env.app_key()` reads either of them.
4. `"navigation": "ssr"` may become `"mpa"`; `"sources": { "ui": "app" }` may become `{ "ui": "" }`. Both work.
5. Add the keys you want: `name`, `components`, `database`, `migrations`, `port`.
6. Make pages that `make:crud` wrote for a table with passwords, tokens or roles again (`--force`, or compare the two): columns are left out by more names now, and those that say who may do what (`role`, `is_admin`, `permissions`) too. Do it as well for a table that has whole numbers past 2^53 or will have them, such as ids of another service: an older page rounds them in the browser, and Delete then removes the row beside the one you meant.
   In a page of v0.4.1, whoever may edit a user can give out rights. It also made empty texts and zeros of NULLs.

### v0.6.1

**Fixed: whole numbers cast to 64 bits in the browser.** `n as usize`, `as u64` and `as isize` of a whole number lost its last digits there: 3 became 0, and 5000 became 4096. The page was right as the server sent it, and wrong after the first change. If you wrote around it, by a cast to `u32` or `f64` first, that still works. `'€' as u8` and `as_i64()` of a `Json` with a fraction are now Rust's too, and `as i32` of an enum or `as i64` of a text in browser code is an error of `lynrs check`.

### Stricter than v0.4.1

Run `lynrs check` after the update. It finds the first three.

- **Guards.** `#[auth]`, `#[permission]`, `#[rate_limit]`, `#[middleware]`, `#[admin]` and the other attributes of Lyn have to be exactly right: a misspelt one, an unknown option, a value of the wrong kind or one that belongs to no function is an error (`LYNRS011`) with its line. Before, some of them were left out without a word, and the function was open. A misspelt `permission` or `onClick` of an element is an error too.
- **`.env`.** A name in `LYN_ENV` or `APP_ENV` that Lyn doesn't know counts as production, and is said once. Development is `development`, `dev`, `local`, `test` or `testing`. A `.env` that is there and can't be read stops the app. Comments after a value, quotes and a tab before a `#` are read as you mean them.
- **The database's name.** `sqlite:` and `file:` before a path are fine. The address of another database is an error, no new file with that name.
- **Jobs.** Pages that follow a job read `The job failed` and no more, also in development. What a job wants to tell visitors it says with `return Err(ctx.for_visitors("..."))`. `lynrs queue:failed` and Studio have the reason. A job whose payload can't be read fails at once. One that was done while the database was away isn't done again: `lynrs queue:work` waits with its end until that is written down.
- **Schedules.** A task whose time can't be read doesn't keep the app from starting: it never runs, and says why. `schedule.call(...)?` gives no error for it any more.
- **Requests.** One that isn't there as a whole after 15 seconds (longer for a large body) gets a 408 or no answer. A body with `Transfer-Encoding` and `Content-Length`, or with a coding other than `chunked`, is refused.
- **The Admin Console** is closed while the app's accounts can't be read (403, and 503 for its API). A rule of `s.admins(...)` that panics lets nobody in.
- **Roles and permissions** that another process takes away are gone at the next request here. While they can't be read, nobody has any, and Access Control answers 503. `<meta name="lyn-permissions">` is only in pages whose browser code asks `is_allowed(...)`: JavaScript of your own that reads it needs an endpoint or a prop.
- **A database file that was replaced** is opened again, with Lyn's tables and the migrations of `s.migrate()`: see [backups](database.md#backups). One that is gone is an error, no new empty file. After SQLite itself ended a transaction, the rest of it is an error too.
- **Models.** `or_where` after `query()` doesn't bring soft-deleted rows back.
- **Visitors.** Limits count an IPv6 network (`/64`) as one visitor. A visitor elsewhere reads that something went wrong, and no more, in development too: the details are for a browser on this computer, and in the terminal.
- **Validation.** `email` takes one address, `url` needs a host, `numeric` is a finite number, and `alpha`, `alpha_num` and `uuid` take text only. An OAuth profile needs an id.
- **Answers.** The address of a redirect goes out in ASCII, percent-encoded. A header with a line break isn't sent. `Cors` adds `Origin` to `Vary`. A 4xx of a service that isn't the service's own answer is a 502. A failing 404 page is a 500.
- **Studio's SQL Runner** stops a statement after ten seconds.
- **Two layout files in one folder** are an error, and so is one component in two files.
