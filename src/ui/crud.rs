//! `lynrs make:crud product title price:float`: a page that lists, adds, changes and deletes the rows of a table, with
//! the migration that makes the table. Studio's CRUD generator writes the same.

use std::fs;
use std::path::{Path, PathBuf};

use super::CrudOptions;
use crate::compiler::LynConfig;
use crate::config::Env;
use crate::db::{Connection, Migrator};
use crate::sync::Held;

/// What was written.
#[derive(Debug, Clone, Default)]
pub struct Crud {
    /// All files, the page last
    pub files: Vec<String>,
    pub page: String,
    /// The page's component, and its address
    pub component: String,
    pub route: String,
    pub table: String,
}

#[derive(Clone, Copy, PartialEq)]
enum Kind {
    Text,
    Long,
    Int,
    Float,
    Bool,
    Date,
}

struct Field {
    name: String,
    kind: Kind,
    /// The page takes it empty too
    optional: bool,
    /// Empty is NULL in the table. An older row may also have an empty text there, and keeps it
    nullable: bool,
    /// SQLite makes a number of a text in it that looks like one
    numeric: bool,
    /// A whole number that a browser may not hold exactly: it goes there as a text
    wide: bool,
}

/// The column that is a table's primary key: `id` in the page.
struct Key {
    column: String,
    text: bool,
    /// SQLite numbers new rows by itself: it is the number that every row has anyway
    given: bool,
    /// As in `Field`
    wide: bool,
}

/// What can't be the name of a field: words of Rust, and what the written code uses itself.
const TAKEN: &[&str] = &[
    "id", "db", "sql", "req", "as", "async", "await", "box", "break", "const", "continue", "crate", "do", "dyn", "else", "enum", "extern", "false", "final", "fn", "for", "gen", "if", "impl", "in", "let", "loop",
    "macro", "match", "mod", "move", "mut", "override", "priv", "pub", "ref", "return", "self", "static", "struct", "super", "trait", "true", "try", "type", "typeof", "union", "unsafe", "unsized", "use", "virtual", "where", "while", "yield",
];

const MAX_FIELDS: usize = 200;

fn plain(name: &str) -> Result<(), String> {
    let ok = name.len() <= 40 && name.starts_with(|c: char| c.is_ascii_lowercase()) && name.chars().all(|c| c.is_ascii_lowercase() || c.is_ascii_digit() || c == '_');
    if ok && !TAKEN.contains(&name) { Ok(()) } else { Err(format!("{:?} can't be a name here: use letters, digits and _, and no word of Rust", name)) }
}

impl Field {
    /// `price:float`, `note:text?` for one that may be empty
    fn read(text: &str) -> Result<Self, String> {
        let (name, kind) = text.trim().split_once(':').unwrap_or((text.trim(), "string"));
        let (kind, optional) = kind.trim().strip_suffix('?').map_or((kind.trim(), false), |k| (k, true));
        let name = name.trim().to_ascii_lowercase();
        plain(&name)?;
        let kind = match kind {
            "string" | "" => Kind::Text,
            "text" => Kind::Long,
            "int" | "integer" => Kind::Int,
            "float" => Kind::Float,
            "bool" | "boolean" => Kind::Bool,
            "date" => Kind::Date,
            other => return Err(format!("{}: there is no type {:?} (string, text, int, float, bool, date)", name, other)),
        };
        if optional && !matches!(kind, Kind::Text | Kind::Long | Kind::Date) {
            return Err(format!("{}: only string, text and date can be empty", name));
        }
        Ok(Self { name, kind, optional, nullable: false, numeric: false, wide: false })
    }

    fn label(&self) -> String {
        let s = self.name.replace('_', " ");
        format!("{}{}", s[..1].to_ascii_uppercase(), &s[1..])
    }
}

/// The databases that say which tables there are: the app's, and one in memory with what its migrations make (`true`).
fn databases(dir: &Path, lyn: &LynConfig) -> Result<Vec<(bool, Connection)>, String> {
    let path = crate::native::rt::serve::database_path(dir, &Env::load_file(dir.join(".env")).readable()?)?;
    let mut all = Vec::new();
    if path.is_file() {
        all.push((false, Connection::open_sqlite(&path.to_string_lossy(), true)?));
    }
    // (migrations that can't run on an empty database say nothing here)
    let folder = dir.join(&lyn.migrations);
    let planned = Connection::open_memory().and_then(|db| Migrator::from_dir(&folder)?.migrate(&db).map(|_| db));
    all.extend(planned.ok().filter(|_| folder.is_dir()).map(|db| (true, db)));
    Ok(all)
}

/// The table that a name means, if there is one: the one with this very name, or else as its rows or all of them are called.
fn table_of(db: &Connection, resource: &str) -> Result<Option<String>, String> {
    let (tables, name) = (db.list_tables()?, snake(resource));
    let names = [resource.trim().to_string(), name.clone(), plural(&name), singular(&name), format!("{}s", name)];
    Ok(names.iter().find_map(|n| tables.iter().find(|t| *t == n).or_else(|| tables.iter().find(|t| t.eq_ignore_ascii_case(n) || snake(t) == *n))).cloned())
}

/// Whether a column holds secrets, by its name: what Studio hides, and every other hash.
fn is_secret(column: &str) -> bool {
    crate::dev::redact::is_secret(column) || column.to_ascii_lowercase().contains("hash")
}

/// Whether a column says who may do what, by its name: whoever may change rows could give themselves everything.
fn is_right(column: &str) -> bool {
    let name = column.to_ascii_lowercase();
    ["role", "roles", "is_admin", "is_staff", "is_superuser", "admin"].contains(&name.as_str()) || name.ends_with("permission") || name.ends_with("permissions")
}

/// A table as a page has it.
struct Columns {
    key: Key,
    fields: Vec<Field>,
    /// Those that hold secrets or say who may do what: they are neither shown nor asked for. `true`: a new row needs a value
    secret: Vec<(String, bool)>,
}

/// The primary key of a table and its other columns, but for those that nobody should see on a page.
fn columns_of(db: &Connection, table: &str) -> Result<Columns, String> {
    if !table.chars().all(|c| c.is_ascii_alphanumeric() || "_- ".contains(c)) || !table.starts_with(|c: char| c.is_ascii_alphabetic()) {
        return Err(format!("there is no page for the table {:?}: its name may have only letters, digits, _, - and spaces, and starts with a letter", table));
    }
    let rows = db.query(&format!("PRAGMA table_info(\"{}\")", table), &[])?;
    let of = |r: &crate::db::Row, k: &str| r.get(k).and_then(|v| v.as_str()).unwrap_or("").to_string();
    let number = |r: &crate::db::Row, k: &str| r.get(k).and_then(|v| v.as_i64()).unwrap_or(0);
    let keys: Vec<_> = rows.iter().filter(|r| number(r, "pk") > 0).map(|r| (of(r, "name"), of(r, "type").to_ascii_uppercase())).collect();
    // (numbers of other services, such as 9007199254740993: a browser would round it, and ask for another row)
    let wide = |name: &str, ty: &str| -> Result<bool, String> {
        let past = format!("SELECT 1 FROM \"{0}\" WHERE \"{1}\" >= {2} OR \"{1}\" <= -{2} LIMIT 1", table, name, 1u64 << 53);
        Ok(ty.contains("BIG") || ty.contains("INT8") || !db.query(&past, &[])?.is_empty())
    };
    let words = |ty: &str| ["CHAR", "CLOB", "TEXT"].iter().any(|t| ty.contains(t));
    let key = match keys.as_slice() {
        [(name, ty)] if (ty.contains("INT") || words(ty)) && name.bytes().all(|b| b.is_ascii_alphanumeric() || b == b'_') => {
            // (one with an index of its own isn't the number that SQLite gives each row)
            let own = db.query(&format!("PRAGMA index_list(\"{}\")", table), &[])?.iter().any(|r| of(r, "origin") == "pk");
            let text = !ty.contains("INT");
            Key { column: name.clone(), text, given: !own, wide: !text && wide(name, ty)? }
        }
        _ => return Err(format!("the table {} needs a primary key that is one column with a whole number or a text", table)),
    };
    // (a page sends the key of each row to the browser)
    if is_secret(&key.column) {
        return Err(format!("the primary key {}.{} holds a secret by its name, so there is no page for it: write one yourself", table, key.column));
    }
    let (mut fields, mut secret) = (Vec::new(), Vec::new());
    for r in &rows {
        let (name, ty) = (of(r, "name"), of(r, "type").to_ascii_uppercase());
        if name == key.column {
            continue;
        }
        let bad = plain(&name).is_err() || key.text && name == "new_id";
        let left_out = name.ends_with("_at") || ty.contains("BLOB") || bad;
        let needed = number(r, "notnull") == 1 && !r.get("dflt_value").is_some_and(|v| *v != crate::db::SqlValue::Null);
        if is_secret(&name) || is_right(&name) {
            secret.push((name, needed));
            continue;
        }
        if left_out && needed {
            let why = if bad { "can't be a name in Rust" } else { "is not for a page" };
            return Err(format!("{}.{} needs a value, and {}: write this page yourself", table, name, why));
        }
        if left_out {
            continue;
        }
        let kind = if ty.contains("BOOL") { Kind::Bool }
            else if ty.contains("INT") { Kind::Int }
            else if ["REAL", "FLOA", "DOUB", "DEC", "NUM"].iter().any(|t| ty.contains(t)) { Kind::Float }
            else if ty == "DATE" { Kind::Date }
            else if ty == "TEXT" { Kind::Long }
            else { Kind::Text };
        // (a text that must be there and has a default, such as 'new': an empty one is neither)
        let (nullable, empty) = (number(r, "notnull") == 0, matches!(of(r, "dflt_value").as_str(), "''" | "\"\""));
        let numeric = !words(&ty) && !matches!(kind, Kind::Int | Kind::Float | Kind::Bool);
        let wide = kind == Kind::Int && wide(&name, &ty)?;
        fields.push(Field { name, kind, optional: nullable || empty, nullable, numeric, wide });
    }
    if fields.is_empty() {
        let hidden = if secret.is_empty() { String::new() } else { format!(" (left out, as they hold secrets or rights by their names: {})", secret.iter().map(|s| s.0.as_str()).collect::<Vec<_>>().join(", ")) };
        return Err(format!("the table {} has no column for a page but its primary key{}", table, hidden));
    }
    Ok(Columns { key, fields, secret })
}

/// One and several, where the endings don't say it.
const IRREGULAR: [(&str, &str); 21] = [
    ("person", "people"), ("child", "children"), ("man", "men"), ("woman", "women"), ("mouse", "mice"), ("foot", "feet"), ("tooth", "teeth"),
    ("movie", "movies"), ("cookie", "cookies"), ("tie", "ties"), ("pie", "pies"), ("cache", "caches"), ("menu", "menus"),
    ("status", "statuses"), ("bonus", "bonuses"), ("bus", "buses"), ("campus", "campuses"), ("virus", "viruses"), ("alias", "aliases"),
    ("analysis", "analyses"), ("axis", "axes"),
];
/// The same for one and several
const SAME: [&str; 7] = ["news", "series", "species", "staff", "equipment", "information", "money"];

/// `order_items`: what stands before its last word, and that word.
fn last_word(name: &str) -> (&str, &str) {
    name.split_at(name.rfind('_').map_or(0, |i| i + 1))
}

fn singular(name: &str) -> String {
    let (before, word) = last_word(name);
    let one = if let Some((one, _)) = IRREGULAR.iter().find(|i| i.1 == word) {
        one.to_string()
    } else if SAME.contains(&word) || ["ss", "us", "is"].iter().any(|e| word.ends_with(e)) {
        word.into()
    } else if let Some(stem) = word.strip_suffix("ies").filter(|s| s.len() > 1 && !s.ends_with(['a', 'e', 'i', 'o', 'u'])) {
        format!("{}y", stem)
    } else if ["sses", "shes", "ches", "xes"].iter().any(|e| word.ends_with(e)) {
        word[..word.len() - 2].into()
    } else {
        word.strip_suffix('s').filter(|s| s.len() > 1).unwrap_or(word).into()
    };
    format!("{}{}", before, one)
}

fn plural(name: &str) -> String {
    let (before, word) = last_word(name);
    let all = if let Some((_, all)) = IRREGULAR.iter().find(|i| i.0 == word) {
        all.to_string()
    } else if SAME.contains(&word) || singular(word) != word {
        word.into() // (they are several already)
    } else if let Some(stem) = word.strip_suffix('y').filter(|s| !s.is_empty() && !s.ends_with(['a', 'e', 'i', 'o', 'u'])) {
        format!("{}ies", stem)
    } else if ["ss", "us", "sh", "ch", "x"].iter().any(|e| word.ends_with(e)) {
        format!("{}es", word)
    } else {
        format!("{}s", word)
    };
    format!("{}{}", before, all)
}

/// Words that SQL reads as its own, so that a name which is one needs quotes.
const SQL_WORDS: &str = " abort action add after all alter always analyze and as asc attach autoincrement before begin between by cascade case cast check collate column commit conflict constraint create cross current current_date current_time current_timestamp database default deferrable deferred delete desc detach distinct do drop each else end escape except exclude exclusive exists explain fail filter first following for foreign from full generated glob group groups having if ignore immediate in index indexed initially inner insert instead intersect into is isnull join key last left like limit match materialized natural no not nothing notnull null nulls of offset on or order others outer over partition plan pragma preceding primary query raise range recursive references regexp reindex release rename replace restrict returning right rollback row rows savepoint select set table temp temporary then ties to transaction trigger unbounded union unique update using vacuum values view virtual when where window with without ";

fn sql_name(name: &str) -> String {
    if SQL_WORDS.contains(&format!(" {} ", name.to_ascii_lowercase())) || name.contains(['-', ' ']) { format!("\"{}\"", name) } else { name.into() }
}

/// Where a new app has what it does before it serves
pub(crate) const BOOT: &str = "app/boot.rs";

pub(crate) const SETUP: &str = r#"// What the app does before it serves: named by "bootstrap" in lyn.json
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
"#;

/// The one of an app that `lynrs new --minimal` made
pub(crate) const SETUP_WITHOUT_DATABASE: &str = r#"// What the app does before it serves: named by "bootstrap" in lyn.json
use lyn::Setup;

pub fn setup(s: &mut Setup) -> Result<(), String> {
    // Who is asking, middlewares, the database: see docs/getting-started.md
    let _ = s;
    Ok(())
}
"#;

/// `OrderItem`, `order_items` or `Order items`, as the name of a table or of one of its rows.
fn snake(name: &str) -> String {
    let mut out = String::new();
    let mut last = '_';
    for c in name.trim().chars() {
        let c = if matches!(c, ' ' | '-') { '_' } else { c };
        if c.is_ascii_uppercase() && last != '_' && !last.is_ascii_uppercase() {
            out.push('_');
        }
        out.push(c.to_ascii_lowercase());
        last = c;
    }
    out
}

/// Writes the page, the migration if there is no such table yet, and the setup of an app without one.
pub fn generate(dir: &Path, resource: &str, fields: &[String], options: &CrudOptions) -> Result<Crud, String> {
    // (two clicks at once: the second one finds what the first one made)
    static ONE_AT_A_TIME: std::sync::Mutex<()> = std::sync::Mutex::new(());
    let _one = ONE_AT_A_TIME.lock().held();
    let force = options.force;
    let lyn = crate::native::settings::load_or_say(dir)?;
    // A table that is there is the one to use, whatever it is called
    let (mut there, mut planned) = (None, false);
    for (later, db) in databases(dir, &lyn)? {
        if let Some(table) = table_of(&db, resource)? {
            (there, planned) = (Some((columns_of(&db, &table)?, table)), later);
            break;
        }
    }
    let name = snake(resource);
    plain(&name)?;
    let table = there.as_ref().map_or_else(|| plural(&name), |t| t.1.clone());
    // (order_items and order_item are the same: the functions are for one, the table is for all)
    let one = singular(&snake(&table));
    let page = crate::compiler::source_file::target(&dir.join(crate::native::run::pages_dir(&lyn)), &name, lyn.extension);
    if page.exists() && !force {
        return Err(format!("{} is already there (--force writes over it)", page.display()));
    }

    let folder = dir.join(super::inside("migrations", &lyn.migrations)?);
    let end = format!("_create_{}.sql", table);
    let old = fs::read_dir(&folder).into_iter().flatten().flatten().find(|e| e.file_name().to_string_lossy().ends_with(&end)).map(|e| e.path());
    // (its migration didn't run yet: with --force and fields it is written again)
    if planned && force && !fields.is_empty() && old.is_some() {
        there = None;
    }
    let new = there.is_none();
    if let Some(old) = old.as_ref().filter(|_| new && !force) {
        return Err(format!("{} is there already, for the table {}: run it with lynrs migrate, or write over it with --force", old.display(), table));
    }
    let Columns { key, fields, secret } = match there {
        Some(_) if !fields.is_empty() => return Err(format!("the table {} is there already: leave the fields out, and the page has its columns", table)),
        Some((f, _)) => f,
        None => {
            let title = ["title".to_string()];
            let fields = if fields.is_empty() { &title[..] } else { fields };
            // (what the developer names is taken as it is named)
            Columns { key: Key { column: "id".into(), text: false, given: true, wide: false }, fields: fields.iter().map(|f| Field::read(f)).collect::<Result<Vec<_>, _>>()?, secret: Vec::new() }
        }
    };
    if let Some(f) = fields.iter().enumerate().find_map(|(i, f)| fields[..i].iter().any(|x| x.name == f.name).then_some(f)) {
        return Err(format!("there are two fields {}", f.name));
    }

    if fields.len() > MAX_FIELDS {
        return Err(format!("a page for {} fields: {} is the most", fields.len(), MAX_FIELDS));
    }

    // The page asks the setup for the database
    let config = dir.join("lyn.json");
    let text = fs::read_to_string(&config).map_or_else(|_| "{}".into(), |t| t.trim_start_matches('\u{feff}').to_string());
    let mut write: Vec<(PathBuf, String)> = Vec::new();
    match &lyn.bootstrap {
        Some(b) => {
            let now = fs::read_to_string(dir.join(b)).unwrap_or_default();
            if now == SETUP_WITHOUT_DATABASE {
                write.push((dir.join(b), SETUP.into())); // (nobody has written in it yet)
            } else if !now.contains("pub fn db(") {
                return Err(format!("{} needs a `pub fn db() -> &'static Connection`, which the page asks for the database: see docs/database.md", b));
            }
        }
        None => {
            let setup = dir.join(BOOT);
            if let Some(there) = [BOOT, "setup.rs"].iter().find(|f| dir.join(f).exists()) {
                return Err(format!("{0} is there, and lyn.json doesn't name it: add \"bootstrap\": \"{0}\"", there));
            }
            let open = text.find('{').ok_or("lyn.json has no {")? + 1;
            let rest = &text[open..];
            let comma = if rest.trim_start().starts_with('}') { "\n" } else { "," };
            let named = format!("{}\n  \"bootstrap\": \"{}\"{}{}", &text[..open], BOOT, comma, rest);
            if crate::native::settings::of_text(&named)?.bootstrap.as_deref() != Some(BOOT) {
                return Err(format!("lyn.json says that there is no setup: write \"bootstrap\": \"{}\" there", BOOT)); // (it is null)
            }
            write.push((setup, SETUP.into()));
            write.push((config, named));
        }
    }
    if new {
        let path = old.unwrap_or_else(|| folder.join(format!("{}{}", crate::http::middleware::now_unix(), end)));
        write.push((path, migration(&table, &fields)));
    }
    let source = code(&name, &one, &table, &Columns { key, fields, secret }, options);
    fits(dir, &lyn, &page, &source)?;
    write.push((page.clone(), source));

    let mut made = Vec::new();
    for (path, text) in write {
        if let Some(d) = path.parent() {
            fs::create_dir_all(d).map_err(|e| format!("{}: {}", d.display(), e))?;
        }
        fs::write(&path, text).map_err(|e| format!("{}: {}", path.display(), e))?;
        made.push(path.to_string_lossy().into_owned());
    }
    Ok(Crud { files: made, page: page.to_string_lossy().into_owned(), component: format!("{}Page", type_name(&one)), route: format!("/{}", name), table })
}

fn camel(s: &str) -> String {
    s.split('_').filter(|w| !w.is_empty()).map(|w| format!("{}{}", w[..1].to_ascii_uppercase(), &w[1..])).collect()
}

/// Refuses a page that the project doesn't compile with: another one has its address, or its functions' names.
fn fits(dir: &Path, lyn: &LynConfig, page: &Path, source: &str) -> Result<(), String> {
    use crate::native::{codegen::translate, run};
    let rel = page.strip_prefix(dir).unwrap_or(page).to_string_lossy().replace('\\', "/");
    let mut all = run::sources(dir, lyn);
    all.retain(|(path, _)| *path != rel);
    let before = translate(all.clone(), &run::pages_dir(lyn)).problems;
    all.push((rel, source.into()));
    let new = |p: &&crate::compiler::Diagnostic| !before.iter().any(|b| b.file == p.file && b.message == p.message);
    match translate(all, &run::pages_dir(lyn)).problems.iter().find(new) {
        Some(p) => Err(format!("the page wouldn't work here, so nothing was written: {}: {}", p.file, p.message)),
        None => Ok(()),
    }
}

/// The type of a row. One that is called as something the page's code uses gets another name.
fn type_name(one: &str) -> String {
    let name = camel(one);
    let used = ["Node", "Vec", "String", "Option", "Some", "None", "Ok", "Err", "Result", "RpcError", "Box", "Json", "Request", "Response", "Clone", "Default", "From", "Into", "State", "Self", "Setup"];
    if used.contains(&name.as_str()) { format!("{}Row", name) } else { name }
}

fn migration(table: &str, fields: &[Field]) -> String {
    let columns: String = fields
        .iter()
        .map(|f| {
            let ty = match f.kind {
                Kind::Text => "VARCHAR(255) NOT NULL",
                Kind::Long => "TEXT NOT NULL",
                Kind::Int => "INTEGER NOT NULL",
                Kind::Float => "REAL NOT NULL",
                Kind::Bool => "BOOLEAN NOT NULL DEFAULT 0",
                Kind::Date => "DATE NOT NULL",
            };
            format!(",\n    {} {}{}", sql_name(&f.name), ty, if f.optional { " DEFAULT ''" } else { "" })
        })
        .collect();
    format!("-- {0}\nCREATE TABLE {1} (\n    id INTEGER PRIMARY KEY AUTOINCREMENT{2}\n);\n\n-- down\nDROP TABLE {1};\n", table, sql_name(table), columns)
}

fn code(name: &str, one: &str, table: &str, columns: &Columns, options: &CrudOptions) -> String {
    let Columns { key, fields, secret } = columns;
    let left_out = match secret.as_slice() {
        [] => String::new(),
        all => {
            // (a name may have anything in it, the end of a line too)
            let names = all.iter().map(|(n, needed)| format!("{}{}", n.replace(|c: char| !c.is_alphanumeric() && c != '_' && c != ' ', "_"), if *needed { " (can't be empty)" } else { "" }));
            let names = names.collect::<Vec<_>>().join(", ");
            let more = if all.iter().any(|s| s.1) { format!("// A new row needs a value for what can't be empty: set it in save_{one}()\n") } else { String::new() };
            format!("// Left out, as they hold secrets or rights: {names}\n{more}")
        }
    };
    // In a text of the page's code: the table and its columns as SQL has them, and the table as a name in Rust
    let quoted = |n: &str| sql_name(n).replace('"', "\\\"");
    let (from_table, table) = (quoted(table), snake(table));
    let label = |name: &str| Field { name: name.to_ascii_lowercase(), kind: Kind::Text, optional: false, nullable: false, numeric: false, wide: false }.label();
    let (ty, title) = (type_name(one), label(&table));
    let each = |f: &dyn Fn(&Field) -> String| fields.iter().map(f).collect::<String>();
    let list = |f: &dyn Fn(&Field) -> String| fields.iter().map(f).collect::<Vec<_>>().join(", ");

    let types = each(&|f| format!("    pub {}: {},\n", f.name, match (f.kind, f.nullable) { _ if f.wide => "String", (Kind::Int, false) => "i64", (Kind::Int, true) => "Option<i64>", (Kind::Float, false) => "f64", (Kind::Float, true) => "Option<f64>", (Kind::Bool, _) => "bool", _ => "String" }));
    let columns = list(&|f| {
        let name = quoted(&f.name);
        let text = if f.numeric || f.wide { format!("CAST({name} AS TEXT)") } else { name.clone() };
        match f.kind {
            Kind::Int | Kind::Float if !f.wide => name,
            Kind::Bool if f.nullable => format!("COALESCE({name}, 0) AS {name}"),
            Kind::Bool => name,
            _ if f.nullable => format!("COALESCE({text}, '') AS {name}"),
            _ if f.numeric || f.wide => format!("{text} AS {name}"),
            _ => name,
        }
    });
    let params = list(&|f| format!("{}: {}", f.name, if f.kind == Kind::Bool { "bool" } else { "&str" }));
    let checks = each(&|f| {
        let (n, l) = (&f.name, f.label());
        let no = |what: &str| format!("return Err(RpcError::new(422, \"{}\"));", what);
        match f.kind {
            Kind::Bool => String::new(),
            Kind::Int if f.nullable => format!("    let {n}: Option<i64> = match {n}.trim() {{ \"\" => None, n => Some(n.parse().map_err(|_| RpcError::new(422, \"{l} is a whole number\"))?) }};\n"),
            Kind::Float if f.nullable => format!("    let {n}: Option<f64> = match {n}.trim() {{ \"\" => None, n => Some(n.parse().ok().filter(|n: &f64| n.is_finite()).ok_or_else(|| RpcError::new(422, \"{l} is a number\"))?) }};\n"),
            Kind::Int => format!("    let {n}: i64 = {n}.trim().parse().map_err(|_| RpcError::new(422, \"{l} is a whole number\"))?;\n"),
            Kind::Float => format!("    let {n}: f64 = {n}.trim().parse().ok().filter(|n: &f64| n.is_finite()).ok_or_else(|| RpcError::new(422, \"{l} is a number\"))?;\n"),
            _ => {
                let most = if f.kind == Kind::Long { 20_000 } else { 255 };
                // (a text is stored as it was typed)
                let mut s = if f.kind == Kind::Date { format!("    let {n} = {n}.trim();\n") } else { String::new() };
                if !f.optional {
                    s += &format!("    if {n}.trim().is_empty() {{\n        {}\n    }}\n", no(&format!("{l} is missing")));
                }
                if f.kind == Kind::Date {
                    s += &format!("    if !{n}.is_empty() && !({n}.len() == 10 && {n}.char_indices().all(|(i, c)| if i == 4 || i == 7 {{ c == '-' }} else {{ c.is_ascii_digit() }})) {{\n        {}\n    }}\n", no(&format!("{l} is a date like 2026-12-31")));
                } else {
                    s += &format!("    if {n}.chars().count() > {most} {{\n        {}\n    }}\n", no(&format!("{l} is too long")));
                }
                s
            }
        }
    });
    let names = list(&|f| quoted(&f.name));
    let number = |f: &Field| matches!(f.kind, Kind::Int | Kind::Float);
    let marks = list(&|f| if f.nullable && !number(f) && f.kind != Kind::Bool { "NULLIF(?, '')".into() } else { "?".into() });
    // (what is empty in the form was NULL or empty: it stays which of the two it was)
    let sets = list(&|f| {
        let name = quoted(&f.name);
        match f.kind {
            Kind::Bool if f.nullable => format!("{name} = COALESCE(NULLIF(?, 0), CASE WHEN {name} IS NOT NULL THEN 0 END)"),
            _ if f.nullable && !number(f) => format!("{name} = COALESCE(NULLIF(?, ''), CASE {name} WHEN '' THEN '' END)"),
            _ => format!("{name} = ?"),
        }
    });
    let as_text = |f: &Field| if f.nullable { format!("row.{}.map_or(String::new(), |n| n.to_string())", f.name) } else { format!("row.{}.to_string()", f.name) };
    let values = list(&|f| format!("{}.into()", f.name));
    let drafts = each(&|f| format!("    let mut new_{} = state({});\n", f.name, if f.kind == Kind::Bool { "false" } else { "String::new()" }));
    let given = list(&|f| if f.kind == Kind::Bool { format!("new_{}", f.name) } else { format!("&new_{}", f.name) });
    let empty = each(&|f| format!(" new_{} = {};", f.name, if f.kind == Kind::Bool { "false" } else { "String::new()" }));
    let edit = each(&|f| match f.kind {
        Kind::Bool => format!(" new_{0} = row.{0};", f.name),
        Kind::Int | Kind::Float if !f.wide => format!(" new_{} = {};", f.name, as_text(f)),
        _ => format!(" new_{0} = row.{0}.clone();", f.name),
    });
    let inputs = each(&|f| {
        let n = &f.name;
        let field = match f.kind {
            Kind::Bool => format!("<input type=\"checkbox\" checked={{new_{n}}} onChange={{|e| new_{n} = e.target.checked}} />"),
            Kind::Long => format!("<textarea value={{new_{n}}} onInput={{|e| new_{n} = e.target.value}}></textarea>"),
            _ => {
                let t = match f.kind { Kind::Int => "type=\"number\" ", Kind::Float => "type=\"number\" step=\"any\" ", Kind::Date => "type=\"date\" ", _ => "" };
                format!("<input {t}value={{new_{n}}} onInput={{|e| new_{n} = e.target.value}} />")
            }
        };
        format!("                <label>{} {}</label>\n", f.label(), field)
    });
    let heads = each(&|f| format!("<th>{}</th>", f.label()));
    let cells = each(&|f| format!("                            <td>{}</td>\n", match f.kind {
        Kind::Bool => format!("{{if row.{0} {{ \"yes\" }} else {{ \"no\" }}}}", f.name),
        _ if f.nullable && number(f) && !f.wide => format!("{{{}}}", as_text(f)),
        _ => format!("{{row.{}}}", f.name),
    }));

    // Its key: a number that SQLite gives, the next one, or a text that somebody writes
    let (id, id_label) = (quoted(&key.column), label(&key.column));
    let selected = if key.wide { format!("CAST({id} AS TEXT) AS id") } else if id == "id" { id.clone() } else { format!("{id} AS id") };
    let (id_type, id_params, editing, given_id, no_id) = if key.text {
        ("String", "id: &str, new_id: &str", "String::new()", "&editing, &new_id", "id.is_empty()")
    } else if key.wide {
        ("String", "id: &str", "String::new()", "&editing", "id.is_empty()")
    } else {
        ("i64", "id: i64", "0", "editing", "id == 0")
    };
    let (row_id, any_id, id_is, id_isnt) = if key.text || key.wide {
        ("&row.id", "&str", "editing.is_empty()", "!editing.is_empty()")
    } else {
        ("row.id", "i64", "editing == 0", "editing != 0")
    };
    let (copied, about) = if key.text {
        ("row.id.clone()", format!("With an empty id, a new one: `new_id` is its {id_label}, and one is made when that is empty too"))
    } else if key.wide {
        ("row.id.clone()", "With an empty id, a new one. (A browser can't hold each number of this table exactly, so its ids go there as text)".to_string())
    } else {
        ("row.id", "With the id 0, a new one".to_string())
    };
    // (one that SQLite doesn't give can be missing: such a row can't be changed by its key)
    // (`id` alone would be the text)
    let number_of = if key.wide { format!("{from_table}.{id}") } else { id.clone() };
    let (of_rows, order) = match (key.given, key.text) {
        (true, _) => (String::new(), format!("{number_of} DESC")),
        (_, true) => (format!(" WHERE {id} <> ''"), id.clone()),
        _ => (format!(" WHERE {id} <> 0"), format!("{number_of} DESC")),
    };
    let insert = match (key.given, key.text) {
        (true, _) => format!("        if db().execute(\"INSERT INTO {from_table} ({names}) VALUES ({marks})\", &[{values}])?.0 == 0 {{\n            return Err(RpcError::new(422, \"The database didn't take it\"));\n        }}\n"),
        (_, true) => format!(
            r#"        let new_id = new_id.trim();
        if new_id.chars().count() > 255 {{
            return Err(RpcError::new(422, "{id_label} is too long"));
        }}
        let new_id = if new_id.is_empty() {{ lyn::crypto::random_hex(16)? }} else {{ new_id.to_string() }};
        if db().execute("INSERT INTO {from_table} ({id}, {names}) VALUES (?, {marks}) ON CONFLICT ({id}) DO NOTHING", &[new_id.into(), {values}])?.0 == 0 {{
            return Err(RpcError::new(422, "There is one with this {id_label} already"));
        }}
"#
        ),
        _ => format!("        if db().execute(\"INSERT INTO {from_table} ({id}, {names}) VALUES ((SELECT COALESCE(MAX({id}), 0) + 1 FROM {from_table}), {marks})\", &[{values}])?.0 == 0 {{\n            return Err(RpcError::new(422, \"The database didn't take it\"));\n        }}\n"),
    };
    let (id_draft, id_empty, id_input, id_head, id_cell) = if key.text {
        (
            "    let mut new_id = state(String::new());\n",
            " new_id = String::new();",
            format!("                {{if editing.is_empty() {{ <label>{id_label} <input value={{new_id}} onInput={{|e| new_id = e.target.value}} placeholder=\"made when it is empty\" /></label> }}}}\n"),
            format!("<th>{id_label}</th>"),
            "                            <td>{row.id}</td>\n",
        )
    } else {
        ("", "", String::new(), String::new(), "")
    };

    let auth = if options.auth { "\n#[auth]" } else { "" };
    // Many rows: the page has a part of them, and goes through them with two buttons
    let (most, window, from, steps) = if options.virtual_list {
        (10_000, ".skip(from).take(50)", "    let mut from: usize = state(0);\n", r#"
            <p>
                <button type="button" disabled={from == 0} onClick={|| from = if from > 50 { from - 50 } else { 0 }}>Previous</button>
                {if rows.is_empty() { 0 } else { from + 1 }} to {min(from + 50, rows.len())} of {rows.len()}
                <button type="button" disabled={from + 50 >= rows.len()} onClick={|| from += 50}>Next</button>
            </p>"#)
    } else {
        (200, "", "", "")
    };

    format!(
        r#"// Written by lynrs make:crud, to change as you like
use crate::bootstrap::db;

{left_out}#[derive(Clone)]
pub struct {ty} {{
    pub id: {id_type},
{types}}}

// (No browser can call this one: only the page and the functions below do)
pub fn list_{table}() -> Result<Vec<{ty}>, RpcError> {{
    Ok(db().select("SELECT {selected}, {columns} FROM {from_table}{of_rows} ORDER BY {order} LIMIT {most}", &[])?)
}}

/// {about}
#[permission("{table}.save", label = "Add and change {title}", group = "{title}")]{auth}
pub fn save_{one}({id_params}, {params}) -> Result<Vec<{ty}>, RpcError> {{
{checks}    if {no_id} {{
{insert}    }} else if db().execute("UPDATE {from_table} SET {sets} WHERE {id} = ?", &[{values}, id.into()])?.0 == 0 {{
        return Err(RpcError::new(404, "It isn't there any more, or can't be changed"));
    }}
    list_{table}()
}}

#[permission("{table}.delete", label = "Delete {title}", group = "{title}")]{auth}
pub fn delete_{one}(id: {any_id}) -> Result<Vec<{ty}>, RpcError> {{
    if db().execute("DELETE FROM {from_table} WHERE {id} = ?", &[id.into()])?.0 == 0 {{
        return Err(RpcError::new(404, "It isn't there any more, or can't be deleted"));
    }}
    list_{table}()
}}

#[route("GET", "/{name}")]
#[permission("{table}.view", label = "View {title}", group = "{title}")]{auth}
pub fn {ty}Page() -> Result<Node, RpcError> {{
    let rows = list_{table}()?;
    return Ok(<{ty}Editor first={{&rows}} />);
}}

pub fn {ty}Editor(first: &[{ty}]) -> Node {{
    let mut rows: Vec<{ty}> = state(first.to_vec());
    let mut editing = state({editing});
    let mut error = state(String::new());
{from}{id_draft}{drafts}
    let clear = || {{ editing = {editing}; error = String::new();{id_empty}{empty} }};
    let save = || match save_{one}({given_id}, {given}) {{
        Ok(all) => {{ rows = all; clear(); }}
        Err(e) => error = e,
    }};
    let remove = |id: {any_id}| match delete_{one}(id) {{
        Ok(all) => {{ rows = all; if editing == id {{ clear(); }} }}
        Err(e) => error = e,
    }};

    return (
        <section class="page-stack">
            <h1>{title}</h1>
            <form permission="{table}.save" onSubmit={{|e| {{ e.prevent_default(); save(); }}}}>
{id_input}{inputs}                <button>{{if {id_is} {{ "Add" }} else {{ "Save" }}}}</button>
                {{if {id_isnt} {{ <button type="button" onClick={{clear}}>Cancel</button> }}}}
            </form>
            <p class="error">{{error}}</p>{steps}
            <table>
                <thead><tr>{id_head}{heads}<th></th></tr></thead>
                <tbody>
                    {{rows.iter(){window}.map(|row| (
                        <tr key={{row.id}}>
{id_cell}{cells}                            <td>
                                <button permission="{table}.save" onClick={{|| {{ editing = {copied}; error = String::new();{edit} }}}}>Edit</button>
                                <button permission="{table}.delete" onClick={{|| remove({row_id})}}>Delete</button>
                            </td>
                        </tr>
                    ))}}
                </tbody>
            </table>
        </section>
    );
}}
"#
    )
}

#[cfg(test)]
mod tests {
    use super::*;
    #[cfg(feature = "sqlite")]
    use crate::temp::Temp;

    #[test]
    fn one_and_several() {
        for (one, all) in [
            ("order", "orders"), ("order_item", "order_items"), ("category", "categories"), ("day", "days"), ("address", "addresses"), ("box", "boxes"), ("branch", "branches"), ("wish", "wishes"), ("status", "statuses"),
            ("person", "people"), ("old_person", "old_people"), ("movie", "movies"), ("size", "sizes"), ("house", "houses"), ("news", "news"), ("tv_series", "tv_series"), ("staff", "staff"), ("bus", "buses"), ("menu", "menus"),
            ("campus", "campuses"), ("analysis", "analyses"), ("cache", "caches"), ("tie", "ties"), ("quiz", "quizs"),
        ] {
            assert_eq!((singular(all).as_str(), plural(one).as_str(), singular(one).as_str(), plural(all).as_str()), (one, all, one, all));
        }
        assert_eq!((snake("OrderItem"), snake("Order items"), snake("order-items"), snake("HTTPLog")), ("order_item".into(), "order_items".into(), "order_items".into(), "httplog".into()));
        assert_eq!((sql_name("order"), sql_name("Group"), sql_name("orders"), sql_name("ord")), ("\"order\"".into(), "\"Group\"".into(), "orders".into(), "ord".into()));
        assert_eq!((type_name("node"), type_name("order_item")), ("NodeRow".into(), "OrderItem".into()));
    }

    #[cfg(feature = "sqlite")]
    fn project(name: &str) -> Temp {
        let dir = Temp::new(&format!("lyn crud é {name}"));
        fs::create_dir_all(dir.join("ui/pages")).unwrap();
        fs::write(dir.join("lyn.json"), "{}").unwrap();
        dir
    }

    /// A table that is there is used as it is: its name, its columns, and no migration that makes another one.
    #[cfg(feature = "sqlite")]
    #[test]
    fn tables_that_are_there() {
        let dir = project("there");
        fs::write(dir.join("lyn.json"), r#"{"pages":"web/screens","migrations":"sql","database":"data/shop.sqlite"}"#).unwrap();
        fs::create_dir_all(dir.join("data")).unwrap();
        let db = Connection::open_sqlite(&dir.join("data/shop.sqlite").to_string_lossy(), true).unwrap();
        db.exec(
            "CREATE TABLE staff (id INTEGER PRIMARY KEY, name TEXT NOT NULL); CREATE TABLE news (id INTEGER PRIMARY KEY, title TEXT); CREATE TABLE person (id INTEGER PRIMARY KEY, name TEXT);
             CREATE TABLE \"order\" (id INTEGER PRIMARY KEY, \"group\" TEXT, amount INT, \"type\" TEXT); CREATE TABLE Categorys (id INTEGER PRIMARY KEY, name TEXT); CREATE TABLE \"order-items\" (id INTEGER PRIMARY KEY, a);
             CREATE TABLE keys (id INTEGER PRIMARY KEY DESC, a); CREATE TABLE lands (Code CHAR(2) PRIMARY KEY, name TEXT NOT NULL, id INT, new_id TEXT) WITHOUT ROWID; CREATE TABLE pairs (a INT, b INT, c, PRIMARY KEY (a, b));
             CREATE TABLE blobs (id BLOB PRIMARY KEY, a); CREATE TABLE odd (\"i d\" INTEGER PRIMARY KEY, a); CREATE TABLE both (id TEXT PRIMARY KEY, new_id TEXT NOT NULL);
             CREATE TABLE \"größen\" (id INTEGER PRIMARY KEY, a); CREATE TABLE loose (a, b); CREATE TABLE texts (id TEXT PRIMARY KEY, a); CREATE TABLE alone (id INTEGER PRIMARY KEY); CREATE TABLE posts (id BIGINT PRIMARY KEY, likes BIGINT, seen INT NOT NULL); CREATE TABLE words (id INTEGER PRIMARY KEY, \"type\" TEXT NOT NULL)",
        )
        .unwrap();
        drop(db);
        let made = |resource: &str| generate(&dir, resource, &[], &CrudOptions::default());
        for (resource, table, route) in [("staff", "staff", "/staff"), ("News", "news", "/news"), ("Person", "person", "/person"), ("order", "order", "/order"), ("category", "Categorys", "/category"), ("OrderItem", "order-items", "/order_item"), ("text", "texts", "/text"), ("land", "lands", "/land"), ("key", "keys", "/key")] {
            let c = made(resource).unwrap_or_else(|e| panic!("{resource}: {e}"));
            assert_eq!((c.table.as_str(), c.route.as_str()), (table, route));
            assert!(c.page.contains("web/screens/") && !c.files.iter().any(|f| f.ends_with(".sql")), "{:?}", c.files);
        }
        assert!(!dir.join("sql").exists());
        let order = fs::read_to_string(dir.join("web/screens/order.lynrs")).unwrap();
        assert!(order.contains(r#"COALESCE(\"group\", '') AS \"group\", amount FROM \"order\" ORDER"#) && order.contains(r#"UPDATE \"order\" SET \"group\" = COALESCE(NULLIF(?, ''), CASE \"group\" WHEN '' THEN '' END), amount = ?"#) && order.contains("pub amount: Option<i64>") && !order.contains("type:"), "{order}");
        let page = |name: &str| fs::read_to_string(dir.join(format!("web/screens/{name}.lynrs"))).unwrap();
        let (items, land, key) = (page("order_item"), page("land"), page("key"));
        assert!(items.contains(r#"FROM \"order-items\" ORDER BY id DESC"#) && items.contains("pub fn save_order_item(id: i64, a: &str)") && !items.contains("MAX("), "{items}");
        assert!(land.contains("SELECT Code AS id, name FROM lands WHERE Code <> '' ORDER BY Code LIMIT") && land.contains("<th>Code</th>") && land.contains("save_land(id: &str, new_id: &str, name: &str)"), "{land}");
        assert!(key.contains("VALUES ((SELECT COALESCE(MAX(id), 0) + 1 FROM keys), NULLIF(?, ''))") && key.contains("WHERE id <> 0"), "{key}");
        // (a table of large numbers, though there are none yet)
        let posts = fs::read_to_string(made("post").unwrap().page).unwrap();
        assert!(posts.contains("pub id: String") && posts.contains("pub likes: String") && posts.contains("pub seen: i64") && posts.contains("SELECT CAST(id AS TEXT) AS id, COALESCE(CAST(likes AS TEXT), '') AS likes, seen FROM posts WHERE id <> 0 ORDER BY posts.id DESC"), "{posts}");
        for (resource, why) in [
            ("größen", "may have only letters"), ("loose", "needs a primary key that is one column"), ("pairs", "needs a primary key that is one column"), ("blobs", "a whole number or a text"), ("odd", "needs a primary key"), ("alone", "has no column for a page"), ("both", "both.new_id needs a value"), ("words", "words.type needs a value, and can't be a name in Rust"),
        ] {
            let e = made(resource).unwrap_err();
            assert!(e.contains(why), "{resource}: {e}");
        }
        assert!(generate(&dir, "staff", &["name".into()], &CrudOptions { force: true, ..Default::default() }).unwrap_err().contains("is there already: leave the fields out"));
        assert!(made("staff").unwrap_err().contains("--force writes over it"));
        // A new one goes where lyn.json says
        let c = generate(&dir, "select", &["order:int".into(), "values".into()], &CrudOptions::default()).unwrap();
        let sql = c.files.iter().find(|f| f.ends_with("_create_selects.sql")).unwrap();
        assert!(sql.contains("/sql/"), "{sql}");
        Migrator::from_dir(dir.join("sql")).unwrap().migrate(&Connection::open_memory().unwrap()).unwrap();
    }

    /// Columns that hold secrets are nowhere in the page but in a comment, and what the developer names is taken.
    #[cfg(feature = "sqlite")]
    #[test]
    fn columns_with_secrets() {
        let dir = project("secrets");
        let to = dir.join("database/migrations");
        fs::create_dir_all(&to).unwrap();
        fs::write(to.join("001_init.sql"), "CREATE TABLE users (id INTEGER PRIMARY KEY, email TEXT NOT NULL, password_hash TEXT NOT NULL, passwd TEXT NOT NULL DEFAULT '', remember_token TEXT, apiKey TEXT, \"pwd\n!\" TEXT, credentials BLOB NOT NULL, class_name TEXT, author TEXT, Role TEXT NOT NULL, roles TEXT NOT NULL DEFAULT '[]', is_admin BOOLEAN, is_staff INT, is_superuser INT, admin INT, permissions TEXT, user_permission TEXT, role_name TEXT, administrator_name TEXT);
            CREATE TABLE visits (token TEXT PRIMARY KEY, page TEXT); CREATE TABLE keys (id INTEGER PRIMARY KEY, secret TEXT, api_key TEXT NOT NULL);\n").unwrap();
        let c = generate(&dir, "user", &[], &CrudOptions::default()).unwrap();
        let page = fs::read_to_string(&c.page).unwrap();
        let (note, rest) = page.split_once("#[derive(Clone)]").unwrap();
        assert!(note.contains("// Left out, as they hold secrets or rights: password_hash (can't be empty), passwd, remember_token, apiKey, pwd__, credentials (can't be empty), Role (can't be empty), roles, is_admin, is_staff, is_superuser, admin, permissions, user_permission\n// A new row needs a value for what can't be empty: set it in save_user()\n"), "{note}");
        for secret in ["pass", "token", "apiKey", "pwd", "credentials", "SELECT *", "roles", "is_admin", "is_staff", " admin:", "_permission"] {
            assert!(!rest.contains(secret), "{secret}: {rest}");
        }
        assert!(rest.contains("SELECT id, email, COALESCE(class_name, '') AS class_name, COALESCE(author, '') AS author, COALESCE(role_name, '') AS role_name, COALESCE(administrator_name, '') AS administrator_name FROM users"), "{rest}");
        let no = |name: &str| generate(&dir, name, &[], &CrudOptions::default()).unwrap_err();
        assert!(no("visit").contains("the primary key visits.token holds a secret"));
        assert!(no("key").contains("but its primary key (left out, as they hold secrets or rights by their names: secret, api_key)"));
        let c = generate(&dir, "door", &["name".into(), "secret".into(), "role".into()], &CrudOptions::default()).unwrap();
        let page = fs::read_to_string(&c.page).unwrap();
        assert!(page.contains("pub secret: String") && page.contains("SELECT id, name, secret, role FROM doors") && !page.contains("Left out"), "{page}");
    }

    /// What the app's migrations make is there, also before they ran, and nobody's file is written over.
    #[cfg(feature = "sqlite")]
    #[test]
    fn tables_of_migrations_that_wait() {
        let dir = project("waiting");
        let to = dir.join("database/migrations");
        fs::create_dir_all(&to).unwrap();
        fs::write(to.join("001_init.sql"), "CREATE TABLE teas (id INTEGER PRIMARY KEY, leaf TEXT NOT NULL);\n").unwrap();
        fs::write(to.join("002_create_cups.sql"), "CREATE TABLE cups (id INTEGER PRIMARY KEY, colour TEXT);\n").unwrap();
        let c = generate(&dir, "tea", &[], &CrudOptions::default()).unwrap();
        assert!(!c.files.iter().any(|f| f.ends_with(".sql")) && fs::read_to_string(&c.page).unwrap().contains("leaf"), "{:?}", c.files);
        assert!(generate(&dir, "cup", &["size".into()], &CrudOptions::default()).unwrap_err().contains("cups is there already"));
        assert!(fs::read_to_string(to.join("002_create_cups.sql")).unwrap().contains("colour"));
        // With --force and fields it is another table: that didn't run yet
        let force = CrudOptions { force: true, ..Default::default() };
        let c = generate(&dir, "cup", &["size:int".into()], &force).unwrap();
        assert!(c.files.iter().any(|f| f.ends_with("002_create_cups.sql")) && fs::read_to_string(to.join("002_create_cups.sql")).unwrap().contains("size INTEGER"));
        // Files that can't run say nothing about tables
        fs::write(to.join("000_broken.sql"), "CREATE TABLE").unwrap();
        assert!(generate(&dir, "cups", &["size:int".into()], &CrudOptions::default()).unwrap_err().contains("run it with lynrs migrate"));
    }

    /// A page that the project doesn't compile with isn't written.
    #[cfg(feature = "sqlite")]
    #[test]
    fn pages_that_dont_fit() {
        let dir = project("fit");
        fs::write(dir.join("ui/pages/shop.lynrs"), "#[route(\"GET\", \"/tea\")]\npub fn Shop() -> Node {\n    return (<p>Tea</p>);\n}\n").unwrap();
        fs::write(dir.join("ui/pages/broken.lynrs"), "pub fn Broken() -> Node { return (<p>); }\n").unwrap();
        let e = generate(&dir, "tea", &[], &CrudOptions::default()).unwrap_err();
        assert!(e.starts_with("the page wouldn't work here, so nothing was written") && e.contains("/tea"), "{e}");
        for left in ["ui/pages/tea.lynrs", "app", "database"] {
            assert!(!dir.join(left).exists(), "{left}");
        }
        assert_eq!(fs::read_to_string(dir.join("lyn.json")).unwrap(), "{}");
        // What was wrong before is not this page's fault
        generate(&dir, "cup", &[], &CrudOptions::default()).unwrap();
        // The same table under its other name
        let e = generate(&dir, "cups", &[], &CrudOptions::default()).unwrap_err();
        assert!(e.contains("list_cups is also in ui/pages/cup.lynrs"), "{e}");
        assert!(!dir.join("ui/pages/cups.lynrs").exists());
    }
}
