# Command Line

`lynrs <command> [folder] [options]`. The folder is the app's, and the current one when you leave it out. `lynrs help` lists the commands.

| Command | Does |
| --- | --- |
| [`new <folder>`](#new) | Makes an app |
| [`serve [folder]`](#serve), or `dev` | Builds the app, runs it, and builds it again when a file changes |
| [`check [folder or file]`](#check) | Finds mistakes in markup and in browser code; with `--full`, in all of the Rust |
| `test [folder]` | The same as `check --full`. The app's own tests run with [`cargo test`](testing.md) |
| [`list [folder]`](#list) | Lists pages, endpoints, server functions, permissions and services |
| [`build [folder]`](building-and-deploying.md) | Makes one optimized program: `dist/app` |
| [`compile <file>`](#compile-cache-and-clear) | Shows the Rust and the JavaScript made of one file |
| `cache [folder]`, `clear [folder]` | Writes the app's Rust to `.lyn-cache/app` without building it; deletes `.lyn-cache` |
| [`make:component <Name>`](#make) or `make`, `make:page <name>` | Write a component; a page |
| `make:crud <name> [fields]`, `make:migration <name> [fields]` | Write a page for a table; a file with SQL |
| [`migrate`, `migrate:status`, `migrate:rollback`](#migrate) | Run the app's SQL files, list them, or undo the last ones |
| [`queue:work` and others, `schedule:work` and others](#jobs-and-schedules) | Do the app's jobs and tasks |
| `ui:list`, `ui:add <Name>` or `--all`, `ui:export`, `ui:install` | [UI components](ui-components.md) |
| `split:plan [folder]`, `service:keygen` | [Microservices](microservices.md) |
| `lsp` | Starts the language server, for [editors](editors.md) |
| `version`, `help` | |

## new

```bash
lynrs new shop            # pages, sign-up and sign-in, a dashboard, and a database
lynrs new shop --minimal  # a page with a counter, and no database
lynrs new shop --api      # GET and POST /api/items with a table, and /api/health
lynrs new shop --saas     # the same as without an option, with projects and settings of each account
lynrs new shop --ext=lrs  # source files end in .lrs instead of .lynrs
```

It writes the [standard layout](project-structure.md): `lyn.json` with every setting, `.env` with a new `APP_KEY`, `app/boot.rs`, pages, a component and the folders for migrations and static files, and lists them. The app's name is the
folder's: `my-shop` is "My Shop". Then it prints what to type next. Only you may read `.env`. In a folder that has files other than `.git` it refuses (`Directory 'shop' already exists and is not empty (pass --force).`); `--force` writes over the files that it makes, `.env` included.

A command finds the app from a folder inside it. Where there is none, it says so and writes nothing: `There is no lyn.json in /home/ann or above: lynrs new my-app makes an app`. A command or an option
that there isn't is refused, with the ones that there are.

## serve

```bash
lynrs serve
lynrs serve ../shop --port 3000 --host 0.0.0.0
```

| Option | Default | |
| --- | --- | --- |
| `--port` | `APP_PORT`, or `"port"` in `lyn.json`, or 8080 | |
| `--host` | `127.0.0.1` | `0.0.0.0` lets other computers connect. [Studio](studio.md) and the admin console still answer only this one |
| `--no-hot` | | Builds the app once and runs it. Changes to files do nothing |

A port that another program has is named before the build: `port 8080 is already in use on 127.0.0.1`. When a build fails, `serve` shows the errors and waits for the next change. With `--no-hot` it ends instead. With `APP_ENV=production` it makes an
optimized build and works as with `--no-hot`; for a server, use [`lynrs build`](building-and-deploying.md).

The first build of an app takes about ten seconds longer, as it compiles `lyn-rust` too.

## check

```bash
lynrs check
# OK: checked 8 source file(s), 0 problems.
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

It exits with 1 when there is an error, and when there is nothing to check: `there are no .lynrs or .lrs files in .`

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

`clear` deletes `.lyn-cache`. Of a [`cache`](project-structure.md) folder with another name only what Lyn made there goes. When that folder is the app's, or
holds one of the app's own (`"cache": "ui"`), nothing is deleted, and the command says why and exits with 1.

## make

Run these in the app's folder. A file that is already there stays as it is, unless you add `--force`.

```bash
lynrs make:component Price             # ui/components/Price.lynrs (or: lynrs make Price)
lynrs make:component cards/Offer       # ui/components/cards/Offer.lynrs
lynrs make:component Rating --island   # with a state and a button
lynrs make:page shop/cart              # ui/pages/shop/cart.lynrs: /shop/cart
lynrs make:crud product title price:float in_stock:bool 'note:text?'
                                       # ui/pages/product.lynrs: /product, and the table products
lynrs make:crud product --fields=title,price:float   # the same fields in one option
lynrs make:migration create_orders total:float       # database/migrations/2026_12_24_231527_create_orders.sql
```

- A component for `billing/Invoice` goes to `ui/billing/` when there is such a folder beside the components, and none among them.
- The files of migrations are named by the time in UTC, and always later than the newest one that is there. Older names (`001_...`, `1797537598_...`) stay valid, and run before them.

- `make:crud` writes a page that lists, adds, changes and deletes the rows of a table, and the migration that makes the table. Types: `string` (also without a type), `text`, `int`, `float`, `bool` and `date`; with `?` (in quotes, for the shell), it may be empty.
- A table that is there already is used as it is, whatever it is called (`make:crud person` finds `people` and `person`, and `make:crud order_item` finds `order-items`), also one that a migration will make. Leave the fields out then: the page has its columns, but not those that hold secrets by their names (`password`, `password_hash`, `remember_token`, `api_key`) or say who may do what (`role`, `roles`, `is_admin`, `is_staff`, `is_superuser`, `admin`, `permissions`): they are neither shown, nor sent to the browser, nor changed. A comment in the page names them, and says which of them a new row needs a value for: set it in the page's `save_...` function. For a new table, the columns are those you name. It needs a primary key that is one column, called `id` or something else: a whole number, or a text. For a text, the page asks for it when you add a row, and makes one when you leave it empty. Rows without a key aren't on the page.
- Text is stored as it was typed. A column that may be NULL may be empty in the form, and is NULL then; editing a row leaves what nobody touched as it is. A `NOT NULL` column has to be filled in, also one with a default, unless that is the empty text. Whole numbers, the key among them, go to the browser as text, as it would round those past 2^53: in the page they are a `String`, and `save_...` checks them.
- Nothing is written when the page wouldn't build with the rest of the project. The page needs the permissions `products.view`, `products.save` and `products.delete`: in an app with accounts, who isn't signed in goes to `/login`, and who is needs a role that has them: the command prints how to give it. In an app without accounts you have them on your own computer, and in production whoever signed in to the Admin Console. `--public` leaves the permissions out: then everybody can change the rows. `--auth` adds `#[auth]`.
- An app without a setup file gets one, `app/boot.rs`, with the function `db()` that the page uses, and so does an app of `lynrs new --minimal` whose setup file you haven't changed. In a setup file of your own, have one [like it](database.md).
- They write in the folders that `"components"`, `"pages"` and `"migrations"` in [lyn.json](project-structure.md#lynjson) name, and refuse one outside the project.
- `make:migration` writes a SQL file that makes a table with the fields that you name; for a name such as `add_colour_to_teas` it is empty, for your own SQL: see [Migrations](database.md#migrations).

## migrate

```bash
lynrs migrate            # Ran 2026_12_24_231527_create_orders
lynrs migrate:status     # ran (batch 1)  2026_12_24_231527_create_orders
lynrs migrate:rollback   # Rolled back 2026_12_24_231527_create_orders
```

They work on the database that `DB_PATH` names, in the environment or in `.env`, or else `"database"` in `lyn.json`, or else `database/app.sqlite`. The files are in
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
