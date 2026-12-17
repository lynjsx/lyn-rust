# Command Line

`lynrs <command> [folder] [options]`. The folder is the app's, and the current one when you leave it out. `lynrs help` lists the commands.

| Command | Does |
| --- | --- |
| [`new <folder>`](#new) | Makes an app |
| [`serve [folder]`](#serve) | Builds the app, runs it, and builds it again when a file changes |
| [`check [folder or file]`](#check) | Finds mistakes in markup and in browser code |
| [`list [folder]`](#list) | Lists pages, server functions, permissions and services |
| [`build [folder]`](building-and-deploying.md) | Makes one optimized program: `dist/app` |
| [`compile <file>`](#compile-cache-and-clear) | Shows the Rust and the JavaScript made of one file |
| `cache [folder]`, `clear [folder]` | Writes the app's Rust to `.lyn-cache/app` without building it; deletes `.lyn-cache` |
| [`make <Name>`](#make) | Writes a component |
| `make:crud <name>`, `make:migration <name>` | Write a page with a form; a file with SQL |
| `ui:list`, `ui:add`, `ui:export`, `ui:install` | [UI components](ui-components.md) |
| `split:plan [folder]`, `service:keygen` | [Microservices](microservices.md) |
| `lsp` | Starts the language server, for [editors](editors.md) |
| `version`, `help` | |

Some commands are there and [do nothing for your app yet](#commands-that-dont-work-yet).

## new

```bash
lynrs new shop            # a page with a server function
lynrs new shop --minimal  # a page with a counter
lynrs new shop --api      # an endpoint, /api/health, and a page without JavaScript
```

It writes `lyn.json`, `.env` with a new `APP_SECRET`, `.gitignore`, `public/style.css` and `ui/pages/index.lynrs`. In a folder that has files it
refuses (`Directory 'shop' already exists and is not empty (pass --force).`); `--force` writes over those five, `.env` included. `--saas` gives the same as no
option.

## serve

```bash
lynrs serve
lynrs serve ../shop --port 3000 --host 0.0.0.0
```

| Option | Default | |
| --- | --- | --- |
| `--port` | `APP_PORT`, or 8080 | |
| `--host` | `127.0.0.1` | `0.0.0.0` lets other computers connect. [Studio](studio.md) and the admin console still answer only this one |
| `--no-hot` | | The open page doesn't update itself. The app is still built again when a file changes, but `serve` ends when a build fails |

Otherwise, when a build fails, `serve` shows the errors and waits for the next change. With `LYN_ENV=production` it makes an optimized build and
works as with `--no-hot`; for a server, use [`lynrs build`](building-and-deploying.md).

## check

```bash
lynrs check
# OK: checked 8 .lynrs file(s), 0 problems.
lynrs check ui/pages/index.lynrs --format json
```

| `--format` | Output |
| --- | --- |
| `text` | `ui/pages/index.lynrs:17:41: [LYNRS012] error: ...` |
| `github` | Annotations for GitHub Actions |
| `json` | `{"filesChecked": 1, "errorCount": 0, "diagnostics": [...]}` |

It exits with 1 when there is an error. Two things to know:

- It doesn't run `rustc`, so a wrong type or a missing `use` isn't found.
- A folder that doesn't exist, or has no `.lynrs` files, is `OK: checked 0 .lynrs file(s), 0 problems.`

### Checking in CI

Build the app: that finds everything.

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
      - run: lynrs check --format github
      - run: lynrs build
```

To run the app's tests as well, see [Testing](testing.md#in-ci).

## list

```text
Pages (1):
  GET    /                        -> Index (ui/pages/index.lynrs, island)

Server RPCs (1):
  save_name (ui/pages/index.lynrs)

Permissions (0):

Services (0): []
```

An `island` has JavaScript of its own; `0-JS static` has none. Server functions are those that a handler calls. `--json` gives the same as JSON.

Endpoints aren't in the list yet, and a layout is, as if it were a page (`/layout`). It isn't one.

## compile, cache and clear

```bash
lynrs compile ui/pages/index.lynrs
lynrs compile ui/pages/index.lynrs --out-js index.js --out-rs index.rs
```

`compile` shows what becomes of a file: useful when a page does something you don't expect. The JavaScript of a static file is `(none: this file is
static)`.

The whole app is in `.lyn-cache/app`, as a normal Cargo package, after `serve`, `build` or `cache`. Its files have the line numbers of yours.

## make

Run these in the app's folder. They write over a file that is already there.

```bash
lynrs make components/Price            # ui/components/Price.lynrs
lynrs make components/Rating --island  # with a state and a button
lynrs make:crud product                # ui/pages/product.lynrs: /product, with permissions
lynrs make:migration orders            # database/migrations/1797537598_orders.sql
```

- `make:crud` writes a page with a form and two server functions that don't store anything yet. Fill in `create_product` and `delete_product`.
- `make:migration` writes a SQL file, and nothing runs it by itself: see [Migrations](database.md#migrations).

## Commands that don't work yet

| Command | What happens |
| --- | --- |
| `migrate`, `migrate:status`, `migrate:rollback` | Print `Executed migrate for .` and do nothing. Run migrations [in the setup file](database.md#migrations) |
| `schedule:list`, `schedule:run`, `schedule:work` | Print `Schedule command 'schedule:list' ready.` and do nothing. Run the [scheduler](queue-and-schedule.md#schedules) in the app |
| `queue:status`, `queue:failed`, `queue:work`, `queue:retry` | Use a database of their own, `.lyn-demo.db`, which they create. Your app's jobs aren't in it: [look at them in Studio](queue-and-schedule.md#looking-at-jobs) |
| `make:model`, `make:job`, `make:mail` | Write a component, like `make` |
| `test` | Does what `check` does. It doesn't run tests: see [Testing](testing.md) |
