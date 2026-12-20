# Command Line

`lynrs <command> [folder] [options]`. The folder is the app's, and the current one when you leave it out. `lynrs help` lists the commands.

| Command | Does |
| --- | --- |
| [`new <folder>`](#new) | Makes an app |
| [`serve [folder]`](#serve) | Builds the app, runs it, and builds it again when a file changes |
| [`check [folder or file]`](#check) | Finds mistakes in markup and in browser code; with `--full`, in all of the Rust |
| `test [folder]` | The same as `check --full`. The app's own tests run with [`cargo test`](testing.md) |
| [`list [folder]`](#list) | Lists pages, endpoints, server functions, permissions and services |
| [`build [folder]`](building-and-deploying.md) | Makes one optimized program: `dist/app` |
| `build [folder] --debug` | Makes the program for a [debugger](editors.md#debug-in-vs-code): `.lyn-cache/app/debug/app` |
| [`compile <file>`](#compile-cache-and-clear) | Shows the Rust and the JavaScript made of one file |
| `cache [folder]`, `clear [folder]` | Writes the app's Rust to `.lyn-cache/app` without building it; deletes `.lyn-cache` |
| [`make <Name>`](#make) | Writes a component |
| `make:crud <name> [fields]`, `make:migration <name>` | Write a page for a table; a file with SQL |
| [`migrate`, `migrate:status`, `migrate:rollback`](#migrate) | Run the app's SQL files, list them, or undo the last ones |
| [`queue:work` and others, `schedule:work` and others](#jobs-and-schedules) | Do the app's jobs and tasks |
| `ui:list`, `ui:add`, `ui:export`, `ui:install` | [UI components](ui-components.md) |
| `split:plan [folder]`, `service:keygen` | [Microservices](microservices.md) |
| `lsp` | Starts the language server, for [editors](editors.md) |
| `version`, `help` | |

## new

```bash
lynrs new shop            # a page with a server function
lynrs new shop --minimal  # a page with a counter
lynrs new shop --api      # an endpoint, /api/health, and a page without JavaScript
```

It writes `lyn.json`, `.env` with a new `APP_SECRET`, `.gitignore`, `public/style.css`, `ui/pages/index.lynrs` and the files to [debug in VS Code](editors.md#debug-in-vs-code). In a folder that has files it
refuses (`Directory 'shop' already exists and is not empty (pass --force).`); `--force` writes over the first five, `.env` included.

## serve

```bash
lynrs serve
lynrs serve ../shop --port 3000 --host 0.0.0.0
```

| Option | Default | |
| --- | --- | --- |
| `--port` | `APP_PORT`, or 8080 | |
| `--host` | `127.0.0.1` | `0.0.0.0` lets other computers connect. [Studio](studio.md) and the admin console still answer only this one |
| `--reuse` | | When this project's `lynrs serve` has the port already, says so and ends with 0. Another server there is still an error |
| `--no-hot` | | Builds the app once and runs it. Changes to files do nothing |

A port that is taken is an error before anything is built: `127.0.0.1:8080 is already in use by another server: stop it, or choose another port with --port`.

When a build fails, `serve` shows the errors and waits for the next change. With `--no-hot` it ends instead. With `LYN_ENV=production` it makes an
optimized build and works as with `--no-hot`; for a server, use [`lynrs build`](building-and-deploying.md).

The first build of an app takes about ten seconds longer, as it compiles `lyn-rust` too.

## check

```bash
lynrs check
# OK: checked 8 .lynrs file(s), 0 problems.
lynrs check --full
lynrs check ui/pages/index.lynrs --format json
```

Without `--full` it looks at the markup and at what becomes JavaScript, in less than a second. `--full` has `rustc` check everything else too, such as
types and missing `use` lines, with the messages at the lines of your files. It works for a folder, not for one file.

| `--format` | Output |
| --- | --- |
| `text` | `ui/pages/index.lynrs:17:41: [LYNRS012] error: ...` |
| `github` | Annotations for GitHub Actions |
| `json` | `{"filesChecked": 1, "errorCount": 0, "diagnostics": [...]}` |

It exits with 1 when there is an error, and when there is nothing to check: `there are no .lynrs files in .`

### Checking in CI

```yaml
# .github/workflows/ci.yml
name: CI
on: [push, pull_request]
jobs:
  app:
    runs-on: ubuntu-latest
    steps:
      - uses: actions/checkout@v4
      - run: sudo apt-get update && sudo apt-get install -y libsqlite3-dev
      - run: git clone https://github.com/lynjsx/lyn-rust "$RUNNER_TEMP/lyn-rust"
      - run: cargo install --path "$RUNNER_TEMP/lyn-rust"
      - run: lynrs check --full --format github
```

To run the app's tests as well, see [Testing](testing.md#in-ci).

## list

```text
Pages (1):
  GET    /                        -> Index (ui/pages/index.lynrs, island)

Endpoints (0):

Server RPCs (1):
  save_name (ui/pages/index.lynrs)

Permissions (0):

Services (0): []
```

An `island` has JavaScript of its own; `0-JS static` has none. `Server RPCs` are the functions that browser code calls. `--json` gives the same as JSON.

## compile, cache and clear

```bash
lynrs compile ui/pages/index.lynrs
lynrs compile ui/pages/index.lynrs --out-js index.js --out-rs index.rs
```

`compile` shows what becomes of a file: useful when a page does something you don't expect. The JavaScript of a static file is `(none: this file is
static)`.

The whole app is in `.lyn-cache/app`, as a normal Cargo package, after `serve`, `build` or `cache`. Its files have the line numbers of yours.

## make

Run these in the app's folder. A file that is already there stays as it is, unless you add `--force`.

```bash
lynrs make components/Price            # ui/components/Price.lynrs
lynrs make components/Rating --island  # with a state and a button
lynrs make:crud product title price:float in_stock:bool 'note:text?'
                                       # ui/pages/product.lynrs: /product, and the table products
lynrs make:migration orders            # database/migrations/1797537598_orders.sql
```

- `make:crud` writes a page that lists, adds, changes and deletes the rows of a table, and the migration that makes the table. Types: `string` (also without a type), `text`, `int`, `float`, `bool` and `date`; with `?` (in quotes, for the shell), it may be empty.
- Without fields, the page has the columns of a table that is there already, but not those named like passwords or tokens. The page needs the permissions `products.view`, `products.save` and `products.delete`: on your computer you have them, other visitors [get them from you](auth-and-middleware.md#permissions).
- An app without a setup file gets one, with the function `db()` that the page uses. In a setup file of your own, have one [like it](database.md).
- `make:migration` writes a SQL file that makes an empty table: see [Migrations](database.md#migrations).

## migrate

```bash
lynrs migrate            # Ran 1797537598_orders
lynrs migrate:status     # ran (batch 1)  1797537598_orders
lynrs migrate:rollback   # Rolled back 1797537598_orders
```

They work on the database that `DB_PATH` names, in the environment or in `.env`, or else `app.db` in the app's folder. The files are in
`database/migrations`, or in the folder that `"migrations"` in `lyn.json` names. See [Migrations](database.md#migrations).

## Jobs and schedules

Jobs and tasks are code of your app, so these commands build the app and have it do them:

| Command | Does |
| --- | --- |
| `queue:work [folder] [--queue mail] [--max 10]` | The jobs that are due, until there are none left |
| `queue:status` | Says how many are waiting, running, done and failed |
| `queue:failed`, `queue:retry` | Lists the failed jobs with their errors; lets them try again |
| `schedule:list` | The tasks with their times |
| `schedule:run` | The tasks that are due in this minute, for `cron` |
| `schedule:work` | The same every minute, until you stop it |

Where there is no Rust, on a server, the [built program](building-and-deploying.md) does the same: `./app queue:work`. See [Queue and Schedule](queue-and-schedule.md).
