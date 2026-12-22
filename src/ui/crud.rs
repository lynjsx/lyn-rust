//! `lynrs make:crud product title price:float`: a page that lists, adds, changes and deletes the rows of a table, with
//! the migration that makes the table. Studio's CRUD generator writes the same.

use std::fs;
use std::path::{Path, PathBuf};

use super::CrudOptions;
use crate::compiler::LynConfig;
use crate::config::Env;
use crate::db::Connection;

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
    optional: bool,
}

/// What can't be the name of a field: words of Rust, and what the written code uses itself.
const TAKEN: &[&str] = &[
    "id", "db", "sql", "req", "as", "async", "await", "box", "break", "const", "continue", "crate", "do", "dyn", "else", "enum", "extern", "false", "final", "fn", "for", "gen", "if", "impl", "in", "let", "loop",
    "macro", "match", "mod", "move", "mut", "override", "priv", "pub", "ref", "return", "self", "static", "struct", "super", "trait", "true", "try", "type", "typeof", "union", "unsafe", "unsized", "use", "virtual", "where", "while", "yield",
];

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
        Ok(Self { name, kind, optional })
    }

    fn label(&self) -> String {
        let s = self.name.replace('_', " ");
        format!("{}{}", s[..1].to_ascii_uppercase(), &s[1..])
    }
}

/// The columns of a table that is there already, but for those that nobody should see on a page.
fn of_table(dir: &Path, table: &str) -> Result<Option<Vec<Field>>, String> {
    let path = crate::native::rt::serve::database_path(dir, &Env::load_file(dir.join(".env")));
    if !path.is_file() {
        return Ok(None);
    }
    let db = Connection::open_sqlite(&path.to_string_lossy(), true)?;
    let rows = db.query(&format!("PRAGMA table_info(\"{}\")", table), &[])?;
    if rows.is_empty() {
        return Ok(None);
    }
    let mut fields = Vec::new();
    let mut id = false;
    for r in &rows {
        let text = |k: &str| r.get(k).and_then(|v| v.as_str()).unwrap_or("").to_string();
        let number = |k: &str| r.get(k).and_then(|v| v.as_i64()).unwrap_or(0);
        let (name, ty) = (text("name"), text("type").to_ascii_uppercase());
        if name == "id" {
            id = number("pk") == 1;
            continue;
        }
        let secret = ["password", "token", "secret", "hash"].iter().any(|w| name.to_ascii_lowercase().contains(w));
        let left_out = secret || name.ends_with("_at") || ty.contains("BLOB") || plain(&name).is_err();
        let needed = number("notnull") == 1 && !r.get("dflt_value").is_some_and(|v| *v != crate::db::SqlValue::Null);
        if left_out && needed {
            return Err(format!("{}.{} needs a value, and is not for a page: write this page yourself", table, name));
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
        fields.push(Field { name, kind, optional: !needed });
    }
    if !id || fields.is_empty() {
        return Err(format!("the table {} needs a column id that is its primary key, and another one", table));
    }
    Ok(Some(fields))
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
    let force = options.force;
    let lyn = LynConfig::load(dir);
    let name = snake(resource);
    plain(&name)?;
    // (order_items and order_item are the same: the functions are for one, the table is for all)
    let one = name.strip_suffix('s').filter(|n| n.len() > 1 && !n.ends_with('s')).unwrap_or(&name).to_string();
    let table = if one == name { format!("{}s", name) } else { name.clone() };
    plain(&one)?;
    let page = dir.join(crate::native::run::pages_dir(&lyn)).join(format!("{}.lynrs", name));
    if page.exists() && !force {
        return Err(format!("{} is already there (--force writes over it)", page.display()));
    }

    let there = of_table(dir, &table)?;
    let new = there.is_none();
    let fields = match there {
        Some(_) if !fields.is_empty() => return Err(format!("the table {} is there already: leave the fields out, and the page has its columns", table)),
        Some(f) => f,
        None if fields.is_empty() => vec![Field::read("title")?],
        None => fields.iter().map(|f| Field::read(f)).collect::<Result<_, _>>()?,
    };
    if let Some(f) = fields.iter().enumerate().find_map(|(i, f)| fields[..i].iter().any(|x| x.name == f.name).then_some(f)) {
        return Err(format!("there are two fields {}", f.name));
    }

    // The page asks the setup for the database
    let config = dir.join("lyn.json");
    let text = fs::read_to_string(&config).unwrap_or_else(|_| "{}".into());
    let bootstrap = crate::json::Json::parse(&text).map_err(|e| format!("lyn.json: {}", e))?.get("bootstrap").and_then(|b| b.as_str()).map(str::to_string);
    let mut write: Vec<(PathBuf, String)> = Vec::new();
    match bootstrap {
        Some(b) => {
            let now = fs::read_to_string(dir.join(&b)).unwrap_or_default();
            if now == SETUP_WITHOUT_DATABASE {
                write.push((dir.join(&b), SETUP.into())); // (nobody has written in it yet)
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
            write.push((setup, SETUP.into()));
            write.push((config, format!("{}\n  \"bootstrap\": \"{}\"{}{}", &text[..open], BOOT, comma, rest)));
        }
    }
    if new {
        let end = format!("_create_{}.sql", table);
        let folder = dir.join(super::inside("migrations", &lyn.migrations)?);
        let old = fs::read_dir(&folder).into_iter().flatten().flatten().find(|e| e.file_name().to_string_lossy().ends_with(&end));
        let path = old.map_or_else(|| folder.join(format!("{}{}", crate::http::middleware::now_unix(), end)), |e| e.path());
        write.push((path, migration(&table, &fields)));
    }
    write.push((page.clone(), code(&name, &one, &table, &fields, options)));

    let mut made = Vec::new();
    for (path, text) in write {
        if let Some(d) = path.parent() {
            fs::create_dir_all(d).map_err(|e| format!("{}: {}", d.display(), e))?;
        }
        fs::write(&path, text).map_err(|e| format!("{}: {}", path.display(), e))?;
        made.push(path.to_string_lossy().into_owned());
    }
    Ok(Crud { files: made, page: page.to_string_lossy().into_owned(), component: format!("{}Page", camel(&one)), route: format!("/{}", name), table })
}

fn camel(s: &str) -> String {
    s.split('_').filter(|w| !w.is_empty()).map(|w| format!("{}{}", w[..1].to_ascii_uppercase(), &w[1..])).collect()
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
            format!(",\n    {} {}{}", f.name, ty, if f.optional { " DEFAULT ''" } else { "" })
        })
        .collect();
    format!("-- {0}\nCREATE TABLE {0} (\n    id INTEGER PRIMARY KEY AUTOINCREMENT{1}\n);\n\n-- down\nDROP TABLE {0};\n", table, columns)
}

fn code(name: &str, one: &str, table: &str, fields: &[Field], options: &CrudOptions) -> String {
    let (ty, title) = (camel(one), Field { name: table.into(), kind: Kind::Text, optional: false }.label());
    let each = |f: &dyn Fn(&Field) -> String| fields.iter().map(f).collect::<String>();
    let list = |f: &dyn Fn(&Field) -> String| fields.iter().map(f).collect::<Vec<_>>().join(", ");

    let types = each(&|f| format!("    pub {}: {},\n", f.name, match f.kind { Kind::Int => "i64", Kind::Float => "f64", Kind::Bool => "bool", _ => "String" }));
    let columns = list(&|f| match f.kind {
        Kind::Int | Kind::Float | Kind::Bool => format!("COALESCE({0}, 0) AS {0}", f.name),
        _ => format!("COALESCE({0}, '') AS {0}", f.name),
    });
    let params = list(&|f| format!("{}: {}", f.name, if f.kind == Kind::Bool { "bool" } else { "&str" }));
    let checks = each(&|f| {
        let (n, l) = (&f.name, f.label());
        let no = |what: &str| format!("return Err(RpcError::new(422, \"{}\"));", what);
        match f.kind {
            Kind::Bool => String::new(),
            Kind::Int => format!("    let {n}: i64 = {n}.trim().parse().map_err(|_| RpcError::new(422, \"{l} is a whole number\"))?;\n"),
            Kind::Float => format!("    let {n}: f64 = {n}.trim().parse().ok().filter(|n: &f64| n.is_finite()).ok_or_else(|| RpcError::new(422, \"{l} is a number\"))?;\n"),
            _ => {
                let most = if f.kind == Kind::Long { 20_000 } else { 255 };
                let mut s = format!("    let {n} = {n}.trim();\n");
                if !f.optional {
                    s += &format!("    if {n}.is_empty() {{\n        {}\n    }}\n", no(&format!("{l} is missing")));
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
    let names = list(&|f| f.name.clone());
    let marks = list(&|_| "?".into());
    let sets = list(&|f| format!("{} = ?", f.name));
    let values = list(&|f| format!("{}.into()", f.name));
    let drafts = each(&|f| format!("    let mut new_{} = state({});\n", f.name, if f.kind == Kind::Bool { "false" } else { "String::new()" }));
    let given = list(&|f| if f.kind == Kind::Bool { format!("new_{}", f.name) } else { format!("&new_{}", f.name) });
    let empty = each(&|f| format!(" new_{} = {};", f.name, if f.kind == Kind::Bool { "false" } else { "String::new()" }));
    let edit = each(&|f| format!(" new_{0} = row.{0}{1};", f.name, match f.kind { Kind::Bool => "", Kind::Int | Kind::Float => ".to_string()", _ => ".clone()" }));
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
    let cells = each(&|f| format!("                            <td>{}</td>\n", if f.kind == Kind::Bool { format!("{{if row.{0} {{ \"yes\" }} else {{ \"no\" }}}}", f.name) } else { format!("{{row.{}}}", f.name) }));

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

#[derive(Clone)]
pub struct {ty} {{
    pub id: i64,
{types}}}

// (No browser can call this one: only the page and the functions below do)
pub fn list_{table}() -> Result<Vec<{ty}>, RpcError> {{
    Ok(db().select("SELECT id, {columns} FROM {table} ORDER BY id DESC LIMIT {most}", &[])?)
}}

/// With the id 0, a new one
#[permission("{table}.save", label = "Add and change {title}", group = "{title}")]{auth}
pub fn save_{one}(id: i64, {params}) -> Result<Vec<{ty}>, RpcError> {{
{checks}    if id == 0 {{
        db().execute("INSERT INTO {table} ({names}) VALUES ({marks})", &[{values}])?;
    }} else if db().execute("UPDATE {table} SET {sets} WHERE id = ?", &[{values}, id.into()])?.0 == 0 {{
        return Err(RpcError::new(404, "It isn't there any more"));
    }}
    list_{table}()
}}

#[permission("{table}.delete", label = "Delete {title}", group = "{title}")]{auth}
pub fn delete_{one}(id: i64) -> Result<Vec<{ty}>, RpcError> {{
    db().execute("DELETE FROM {table} WHERE id = ?", &[id.into()])?;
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
    let mut editing = state(0);
    let mut error = state(String::new());
{from}{drafts}
    let clear = || {{ editing = 0; error = String::new();{empty} }};
    let save = || match save_{one}(editing, {given}) {{
        Ok(all) => {{ rows = all; clear(); }}
        Err(e) => error = e,
    }};
    let remove = |id: i64| match delete_{one}(id) {{
        Ok(all) => {{ rows = all; if editing == id {{ clear(); }} }}
        Err(e) => error = e,
    }};

    return (
        <section class="page-stack">
            <h1>{title}</h1>
            <form permission="{table}.save" onSubmit={{|e| {{ e.prevent_default(); save(); }}}}>
{inputs}                <button>{{if editing == 0 {{ "Add" }} else {{ "Save" }}}}</button>
                {{if editing != 0 {{ <button type="button" onClick={{clear}}>Cancel</button> }}}}
            </form>
            <p class="error">{{error}}</p>{steps}
            <table>
                <thead><tr>{heads}<th></th></tr></thead>
                <tbody>
                    {{rows.iter(){window}.map(|row| (
                        <tr key={{row.id}}>
{cells}                            <td>
                                <button permission="{table}.save" onClick={{|| {{ editing = row.id; error = String::new();{edit} }}}}>Edit</button>
                                <button permission="{table}.delete" onClick={{|| remove(row.id)}}>Delete</button>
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
