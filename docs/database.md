# Database

Lyn Rust has a driver for SQLite, a query builder, migrations and simple models. It uses the system's SQLite library and no crates.
Open the database in the [setup file](getting-started.md#the-setup-file) and keep it in a static:

```rust
// app/boot.rs
use std::sync::OnceLock;
use lyn::db::Connection;
use lyn::Setup;

static DB: OnceLock<Connection> = OnceLock::new();

pub fn db() -> &'static Connection {
    DB.get().expect("setup() opens the database")
}

pub fn setup(s: &mut Setup) -> Result<(), String> {
    let db = s.open_db()?;
    for name in s.migrate()? {
        println!("migrated {name}");
    }
    let _ = DB.set(db);
    Ok(())
}
```

The tables come from SQL files, which `s.migrate()` runs once each:

```sql
-- database/migrations/001_notes.sql
CREATE TABLE notes (id INTEGER PRIMARY KEY, body TEXT NOT NULL, done INTEGER NOT NULL DEFAULT 0);

-- down
DROP TABLE notes;
```

```rust
// ui/pages/index.lynrs
use crate::bootstrap::db;

#[derive(Clone)]
pub struct Note {
    pub id: i64,
    pub body: String,
    pub done: bool,
}

pub fn notes() -> Result<Vec<Note>, RpcError> {
    Ok(db().select::<Note>("SELECT id, body, done FROM notes ORDER BY id DESC LIMIT 50", &[])?)
}

pub fn add_note(body: &str) -> Result<Vec<Note>, RpcError> {
    if body.trim().is_empty() { return Err(RpcError::bad_request("Write something first")); }
    db().execute("INSERT INTO notes (body) VALUES (?)", &[body.trim().into()])?;
    notes()
}

pub fn set_done(id: i64, done: bool) -> Result<Vec<Note>, RpcError> {
    db().execute("UPDATE notes SET done = ? WHERE id = ?", &[done.into(), id.into()])?;
    notes()
}

pub fn Index() -> Node {
    let mut rows: Vec<Note> = state(notes().unwrap_or_default());
    let mut draft = state("");
    let mut error = state("");

    return (
        <main>
            <form onSubmit={|e| {
                e.prevent_default();
                match add_note(draft) {
                    Ok(list) => { rows = list; draft = ""; error = ""; }
                    Err(e) => error = e,
                }
            }}>
                <input value={draft} onInput={|e| draft = e.target.value} />
                <button>Add</button>
            </form>
            <p class="error">{error}</p>
            <ul>
                {rows.iter().map(|n| (
                    <li key={n.id}>
                        <label><input type="checkbox" checked={n.done} onChange={|| rows = set_done(n.id, !n.done)} /> {n.body}</label>
                    </li>
                ))}
            </ul>
        </main>
    );
}
```

With `Result<_, RpcError>`, an error of the database is for you: `?` logs it, and the visitor sees `Internal Server Error`. What the visitor may read you say yourself, as in `add_note`: see [Errors](#errors).

## Connection

| | |
| --- | --- |
| `s.open_db()` | The app's database, in the setup: the file that `DB_PATH` names in the environment or `.env`, or `"database"` in [lyn.json](project-structure.md#lynjson), or `database/app.sqlite`. `lynrs migrate` and [Studio](studio.md) use the same one |
| `Connection::open_sqlite("data.db", true)` | Another file. It is made if needed. `true` turns on write-ahead logging, which you want for an app |
| `Connection::open_memory()` | A database in memory, for tests |

Foreign keys are checked. A `Connection` can be cloned and used from any thread; the clones are one connection, so queries run one after another.

| Call | Gives |
| --- | --- |
| `db.select::<Note>(sql, &[...])`, `db.select_one::<Note>(...)` | `Vec<Note>`, `Option<Note>`: a struct of a `.lynrs` file, from the columns with the names of its fields. 1 and 0 become a `bool` |
| `db.query(sql, &[...])` | `Vec<Row>`. A `Row` is a map from column name to `SqlValue` |
| `db.query_one(sql, &[...])` | `Option<Row>` |
| `db.execute(sql, &[...])` | `(changed rows, id of the last insert)` |
| `db.scalar_int(sql, &[...])`, `db.scalar_string(sql, &[...])` | The first value. `scalar_int` gives 0 when there is none |
| `db.exec(sql)` | Nothing. Several statements at once, without values |

All give a `Result` with a `String` error. Put values in with `?` and the list, **never with `format!`**:

```rust
// in setup()
let db = lyn::db::Connection::open_memory()?;
db.exec("CREATE TABLE teas (id INTEGER PRIMARY KEY, name TEXT, price REAL, country TEXT)")?;
let (_, id) = db.execute("INSERT INTO teas (name, price, country) VALUES (?, ?, ?)", &["Sencha".into(), 4.5.into(), lyn::db::SqlValue::Null])?;
let row = db.query_one("SELECT * FROM teas WHERE id = ?", &[id.into()])?.expect("it is there");
assert_eq!(row["name"].as_str(), Some("Sencha"));
assert_eq!(row["price"].as_f64(), Some(4.5));
assert_eq!(db.scalar_int("SELECT COUNT(*) FROM teas", &[])?, 1);
```

`i64`, `i32`, `f64`, `bool`, `&str` and `String` become a `SqlValue` with `.into()`. A `bool` is stored as 1 or 0. Text, numbers and blobs of a row are read with
`as_str()`, `as_i64()`, `as_f64()`, or a `match` on `SqlValue`. A column that isn't in the query makes `r["name"]` panic.

## The query builder

For conditions that depend on input:

```rust
// in setup()
use lyn::db::{Connection, QueryBuilder};

let db = Connection::open_memory()?;
db.exec("CREATE TABLE teas (id INTEGER PRIMARY KEY, name TEXT, price REAL, stock INTEGER NOT NULL DEFAULT 0)")?;
QueryBuilder::table("teas").insert(&db, &[("name", "Sencha".into()), ("price", 4.5.into())])?;

let search = "sen";
let mut q = QueryBuilder::table("teas").select(&["id", "name"]).where_op("price", "<=", 5.0);
if !search.is_empty() {
    q = q.where_op("name", "LIKE", format!("%{search}%"));
}
let rows = q.order_by("name", "asc").limit(20).offset(0).get(&db)?;
assert_eq!(rows.len(), 1);

let changed = QueryBuilder::table("teas").where_eq("id", 1).update(&db, &[("stock", 12.into())])?;
assert_eq!(changed, 1);
```

| | |
| --- | --- |
| `where_eq(col, v)`, `where_op(col, op, v)`, `where_in(col, vec![...])`, `where_not_in`, `where_null(col)`, `where_not_null` | Joined with `AND`. `op` is `=`, `!=`, `<>`, `<`, `<=`, `>`, `>=`, `LIKE` or `NOT LIKE` |
| `or_where(col, op, v)` | Joined with `OR` |
| `where_group(\|q\| q...)`, `or_where_group(\|q\| q...)` | Conditions in parentheses |
| `select(&["title", "users.name as author"])`, `distinct()` | The columns |
| `order_by(col, "desc")`, `limit(n)`, `offset(n)` | |
| `get`, `get_as::<Note>`, `first`, `count`, `exists` | Read. `count` leaves out `limit` and `offset`, for the number of pages |
| `pluck(&db, col)`, `value(&db, col)` | One column of all rows, or of the first |
| `sum(&db, col)`, `avg`, `min`, `max` | One number |
| `insert`, `update`, `delete`, `upsert(&db, &data, &["sku"], &["stock"])` | Write. **Without a `where`, `update` and `delete` change all rows**; with a `limit`, an order or a join they are an error |

Names of tables and columns can be letters, digits and `_` only, so a sort column from a URL is safe: another one gives `Invalid SQL identifier '...'`.

### Joins, groups and parentheses

```rust
// in setup()
use lyn::db::{Connection, QueryBuilder};

let db = Connection::open_memory()?;
db.exec("CREATE TABLE users (id INTEGER PRIMARY KEY, name TEXT); CREATE TABLE notes (id INTEGER PRIMARY KEY, user_id INTEGER, title TEXT, stars INTEGER)")?;
db.exec("INSERT INTO users VALUES (1, 'Ann'), (2, 'Bob'); INSERT INTO notes VALUES (1, 1, 'tea', 3), (2, 1, 'milk', 5), (3, 2, 'tea', 1)")?;

let best = QueryBuilder::table("notes")
    .join("users", "users.id", "=", "notes.user_id")
    .select(&["notes.title", "users.name as author"])
    .where_eq("users.name", "Ann")
    .where_group(|q| q.where_eq("title", "tea").or_where("stars", ">", 4))
    .get(&db)?;
assert_eq!(best.len(), 2);

let per_user = QueryBuilder::table("notes")
    .select(&["user_id"])
    .select_count("notes")
    .select_sum("stars", "stars")
    .group_by(&["user_id"])
    .having("notes", ">", 1)
    .get(&db)?;
assert_eq!(per_user[0]["stars"].as_i64(), Some(8));
```

`left_join` keeps the rows without a partner. Two columns with one name overwrite each other in a row: give one another name with `as`.

## Transactions

```rust
// in setup()
let db = lyn::db::Connection::open_memory()?;
db.exec("CREATE TABLE accounts (id INTEGER PRIMARY KEY, cents INTEGER NOT NULL); INSERT INTO accounts VALUES (1, 500), (2, 0)")?;

let moved = db.transaction(true, |db| {
    let left = db.scalar_int("SELECT cents FROM accounts WHERE id = 1", &[])?;
    if left < 300 { return Err("Not enough".into()); }
    db.execute("UPDATE accounts SET cents = cents - 300 WHERE id = 1", &[])?;
    db.execute("UPDATE accounts SET cents = cents + 300 WHERE id = 2", &[])?;
    Ok(left - 300)
})?;
assert_eq!(moved, 200);
```

An `Err` or a panic rolls back. `true` takes the write lock at the start: use it when you read first and write after. A transaction inside another one is a
savepoint.

What others should hear of only when it is saved goes in `after_commit`. It never happens after a rollback. A transaction that you begin with `db.exec("BEGIN")` counts too, but it stays open
after an error or a `return` in between, so prefer `transaction`:

```rust
// in setup()
let db = lyn::db::Connection::open_memory()?;
db.exec("CREATE TABLE orders (id INTEGER PRIMARY KEY, item TEXT)")?;
db.transaction(true, |db| {
    let (_, id) = db.execute("INSERT INTO orders (item) VALUES ('tea')", &[])?;
    db.after_commit(move || println!("order {id} is in: tell the kitchen"))
})?;
```

While one is open, other threads wait for it, five seconds at most (`The database is busy: another transaction is still open`). So don't call another service or
send mail in one.

## Migrations

The `.sql` files in `database/migrations` (or the folder that `"migrations"` in `lyn.json` names) run once each, in the order of their names, each in a transaction. The table `_lyn_migrations` has the names of those that ran.

- What follows a line `-- down` undoes the file. Without it, the file can't be undone.
- `lynrs make:migration orders` writes one, with the time in its name.
- `s.migrate()` in the setup runs the new ones when the app starts, so a new version brings its tables along. The built program reads the files too, so [copy the folder](building-and-deploying.md) with it.
- `lynrs migrate`, `migrate:status` and `migrate:rollback` do it [by hand](cli.md#migrate). `rollback` undoes all that ran together the last time.
- Don't change a file that ran somewhere: write another one.

In Rust, `lyn::db::Migrator` does the same with SQL from anywhere: `m.add(name, up, down)`, or `Migrator::from_dir(folder)`, then `m.migrate(&db)`, `m.rollback(&db)` and `m.status(&db)`.

There is a builder for tables, too:

```rust
// in setup()
use lyn::db::{Connection, Schema};

let db = Connection::open_memory()?;
Schema::create(&db, "shops", |t| {
    t.id();
    t.text("name");
    Ok(())
})?;
Schema::create(&db, "products", |t| {
    t.id();
    t.varchar("sku", 20).unique();       // at most 20 characters
    t.text("note").nullable();           // the others can't be null
    t.int("cents").default(0);
    t.boolean("on_sale").default(false);
    t.foreign_id("shop_id", "shops").on_delete("cascade");   // the id of a row of shops, with an index
    t.index(&["on_sale", "cents"]);
    t.unique(&["shop_id", "sku"]);
    t.timestamps();                      // created_at, updated_at: seconds since 1970, set on insert
    t.soft_deletes();                    // deleted_at
    Ok(())
})?;
Schema::add(&db, "products", |t| {       // columns that the table doesn't have yet
    t.text("color").default("white");
    Ok(())
})?;
Schema::drop_if_exists(&db, "old_products")?;
```

There are also `float`, `decimal(name, digits, after_point)`, `date`, `json` and `blob`. `create` leaves a table that is there as it is. SQLite keeps a `decimal` as a float, so count money in cents. A `ModelRepo` with
`with_timestamps()` keeps `updated_at`.

## Backups

`VACUUM INTO` writes a copy of the database into a new file, also while the app runs:

```bash
sqlite3 database/app.sqlite "VACUUM INTO 'backup.sqlite'"
```

To go back to one, stop the app, delete `app.sqlite-wal` and `app.sqlite-shm` beside the database, put the backup in its place, and start the app. While the app runs, use `mv` from a folder of the same disk, never `cp`: `cp` writes
into the file that the app has open. The app then opens the new file with its next question, makes the tables of Lyn's that aren't there (accounts, sessions, jobs, roles), and runs the migrations if the setup has `s.migrate()`.
What else the setup saves, such as roles that it creates, comes with the next start.

## Models

A `ModelRepo` describes a table, what may be written to it, and what belongs to its rows:

```rust
// in setup()
use lyn::db::{Connection, ModelRepo};

let db = Connection::open_memory()?;
db.exec("CREATE TABLE users (id INTEGER PRIMARY KEY, name TEXT, role TEXT DEFAULT 'member', password_hash TEXT, deleted_at INTEGER)")?;
db.exec("CREATE TABLE notes (id INTEGER PRIMARY KEY, user_id INTEGER, title TEXT)")?;

let users = ModelRepo::new("users").fillable(&["name"]).hidden(&["password_hash"]).with_soft_deletes();
let notes = ModelRepo::new("notes").fillable(&["title", "user_id"]).belongs_to("user", &users, "user_id");
let users = users.has_many("notes", &notes, "user_id");

let ann = users.create(&db, &[("name", "Ann".into()), ("role", "admin".into())])?;   // role isn't fillable: left out
notes.create(&db, &[("title", "Buy tea".into()), ("user_id", ann.into())])?;

let rows = notes.query().order_by("id", "desc").limit(50).get(&db)?;
let json = notes.with(&db, &rows, &["user"])?;                                       // each note with its user
assert_eq!(json[0]["user"]["name"].as_str(), Some("Ann"));
assert!(json[0]["user"].get("password_hash").is_none());

let changed = users.update(&db, ann, &[("name", "Anna".into())]).map_err(|e| e.message)?;
assert_eq!(changed, ["name"]);                                                       // what is different now
users.delete_by_id(&db, ann)?;                                                       // sets deleted_at
assert!(users.find(&db, ann)?.is_none());
users.restore(&db, ann)?;
```

- Without `fillable`, `create` and `update` refuse everything: `No mass-assignable attributes provided (check ModelRepo::fillable)`.
- `hidden` columns are never in the JSON of `with` and `to_public_json`, also not for rows that came along. A `Row` of your own query still has them.
- `with(&db, &rows, &["user", "comments.author"])` asks one query for each relation, however many rows there are.
- `query()`, `find` and relations leave out soft-deleted rows, whatever `where` and `or_where` say after `query()`, also when it changes or deletes rows. Queries of your own don't.
- `update` writes only what differs, and sets `updated_at` if the model has `with_timestamps()`. `changes(&row, &data)` says what would.
- `find_or_fail` and `update` give an `RpcError` with status 404 for a missing row. When the query itself fails, the error is logged and the visitor sees
  `Internal Server Error`.

## Errors

What the visitor sees depends on the type of the error that your function returns:

| The function returns | After `db.execute(...)?` fails |
| --- | --- |
| `Result<_, RpcError>` | The log has the database's message, the visitor sees `Internal Server Error` |
| `Result<_, Box<dyn std::error::Error>>` | The same. Everything else with `?` is hidden as well |
| `Result<_, String>` | **The visitor reads the database's message.** Use this for texts of your own only |

## Pages that follow the database

`s.live.watch(&db, "notes", "notes")` in the setup file tells the open pages when a table changes: see [Live Updates](live.md).

## Looking at the data

[Studio](studio.md) has the tables, and the queries of each request with their times. The query log is kept in memory, 200 statements long, in production as well.

## Common mistakes

| What you see | Cause |
| --- | --- |
| ``unresolved import `crate::bootstrap::db` `` | `db()` must be `pub` in the setup file, and `"bootstrap"` set in `lyn.json` |
| `setup() opens the database` in a panic | Something asked for the database before `DB.set(...)` |
| `no such table: notes` | The migration has a name that already ran. Give it a new name |
| `delete() takes the rows of `where` in one table` | A `limit`, an order or a join with `update` or `delete`. Get the ids first, then `where_in("id", ids)` |
| `UNIQUE constraint failed: ...` | From SQLite. Catch it where you insert, and say something useful |
