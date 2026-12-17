//! Multi-dialect hardened QueryBuilder, Schema Builder, Migrator, and ActiveRecord ModelRepo.
//!
//! Security hardening:
//! - H-21: Mass assignment default-closed (`guarded = ["*"]` by default; normalized trim + case-fold).
//! - H-22: Strict SQL identifier validation (`^[A-Za-z_][A-Za-z0-9_]*$`, zero NULs, dialect quoting),
//!   operator allowlist (`= != <> < <= > >= LIKE NOT LIKE`), all values strictly bound as parameters.

use std::collections::{BTreeMap, BTreeSet};

use crate::db::sqlite::{row_to_json, Connection, Row, SqlValue};
use crate::http::rpc::RpcError;
use crate::json::Json;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Dialect {
    Sqlite,
    Postgres,
    Mysql,
    SqlServer,
}

const ALLOWED_OPS: &[&str] = &["=", "!=", "<>", "<", "<=", ">", ">=", "LIKE", "NOT LIKE"];

/// Validates a SQL identifier against `^[A-Za-z_][A-Za-z0-9_]*$` (H-22).
pub fn validate_ident(name: &str) -> Result<(), String> {
    let bytes = name.as_bytes();
    if bytes.is_empty() || !(bytes[0].is_ascii_alphabetic() || bytes[0] == b'_') {
        return Err(format!("Invalid SQL identifier '{}'", name));
    }
    if !bytes.iter().all(|b| b.is_ascii_alphanumeric() || *b == b'_') {
        return Err(format!("Invalid SQL identifier '{}'", name));
    }
    Ok(())
}

/// Quotes a validated SQL identifier according to the target dialect (H-22).
pub fn quote_ident(dialect: Dialect, name: &str) -> Result<String, String> {
    validate_ident(name)?;
    Ok(match dialect {
        Dialect::Sqlite | Dialect::Postgres => format!("\"{}\"", name),
        Dialect::Mysql => format!("`{}`", name),
        Dialect::SqlServer => format!("[{}]", name),
    })
}

pub fn validate_op(op: &str) -> Result<String, String> {
    let upper = op.trim().to_ascii_uppercase();
    if ALLOWED_OPS.contains(&upper.as_str()) {
        Ok(upper)
    } else {
        Err(format!("Disallowed SQL comparison operator '{}'", op))
    }
}

#[derive(Debug, Clone)]
struct WhereClause {
    boolean: &'static str,
    col: String,
    op: String,
    val: Option<SqlValue>,
    in_vals: Option<Vec<SqlValue>>,
    is_null: Option<bool>,
}

#[derive(Debug, Clone)]
pub struct QueryBuilder {
    dialect: Dialect,
    table: String,
    columns: Vec<String>,
    wheres: Vec<WhereClause>,
    orders: Vec<(String, &'static str)>,
    limit: Option<usize>,
    offset: Option<usize>,
    lock_for_update: bool,
}

impl QueryBuilder {
    pub fn table(table: impl Into<String>) -> Self {
        Self::with_dialect(Dialect::Sqlite, table)
    }

    pub fn with_dialect(dialect: Dialect, table: impl Into<String>) -> Self {
        Self {
            dialect,
            table: table.into(),
            columns: Vec::new(),
            wheres: Vec::new(),
            orders: Vec::new(),
            limit: None,
            offset: None,
            lock_for_update: false,
        }
    }

    pub fn select(mut self, cols: &[&str]) -> Self {
        self.columns = cols.iter().map(|s| (*s).to_string()).collect();
        self
    }

    pub fn where_eq(self, col: &str, val: impl Into<SqlValue>) -> Self {
        self.where_op(col, "=", val)
    }

    pub fn where_op(mut self, col: &str, op: &str, val: impl Into<SqlValue>) -> Self {
        self.wheres.push(WhereClause {
            boolean: "AND",
            col: col.to_string(),
            op: op.to_string(),
            val: Some(val.into()),
            in_vals: None,
            is_null: None,
        });
        self
    }

    pub fn or_where(mut self, col: &str, op: &str, val: impl Into<SqlValue>) -> Self {
        self.wheres.push(WhereClause {
            boolean: "OR",
            col: col.to_string(),
            op: op.to_string(),
            val: Some(val.into()),
            in_vals: None,
            is_null: None,
        });
        self
    }

    pub fn where_in(mut self, col: &str, vals: Vec<SqlValue>) -> Self {
        self.wheres.push(WhereClause {
            boolean: "AND",
            col: col.to_string(),
            op: "IN".to_string(),
            val: None,
            in_vals: Some(vals),
            is_null: None,
        });
        self
    }

    pub fn where_null(mut self, col: &str) -> Self {
        self.wheres.push(WhereClause {
            boolean: "AND",
            col: col.to_string(),
            op: "IS NULL".to_string(),
            val: None,
            in_vals: None,
            is_null: Some(true),
        });
        self
    }

    pub fn order_by(mut self, col: &str, dir: &str) -> Self {
        let d = if dir.trim().eq_ignore_ascii_case("DESC") { "DESC" } else { "ASC" };
        self.orders.push((col.to_string(), d));
        self
    }

    pub fn limit(mut self, n: usize) -> Self {
        self.limit = Some(n);
        self
    }

    pub fn offset(mut self, n: usize) -> Self {
        self.offset = Some(n);
        self
    }

    pub fn lock_for_update(mut self) -> Self {
        self.lock_for_update = true;
        self
    }

    pub fn to_select_sql(&self) -> Result<(String, Vec<SqlValue>), String> {
        let qtable = quote_ident(self.dialect, &self.table)?;
        let cols_sql = if self.columns.is_empty() {
            "*".to_string()
        } else {
            let mut parts = Vec::with_capacity(self.columns.len());
            for c in &self.columns {
                parts.push(quote_ident(self.dialect, c)?);
            }
            parts.join(", ")
        };

        let mut sql = format!("SELECT {} FROM {}", cols_sql, qtable);
        let mut params = Vec::new();
        self.append_where_sql(&mut sql, &mut params)?;

        if !self.orders.is_empty() {
            sql.push_str(" ORDER BY ");
            for (i, (col, dir)) in self.orders.iter().enumerate() {
                if i > 0 {
                    sql.push_str(", ");
                }
                sql.push_str(&quote_ident(self.dialect, col)?);
                sql.push(' ');
                sql.push_str(dir);
            }
        }
        if let Some(lim) = self.limit {
            sql.push_str(&format!(" LIMIT {}", lim));
        }
        if let Some(off) = self.offset {
            sql.push_str(&format!(" OFFSET {}", off));
        }
        if self.lock_for_update && matches!(self.dialect, Dialect::Postgres | Dialect::Mysql) {
            sql.push_str(" FOR UPDATE");
        }
        Ok((sql, params))
    }

    fn append_where_sql(&self, sql: &mut String, params: &mut Vec<SqlValue>) -> Result<(), String> {
        if self.wheres.is_empty() {
            return Ok(());
        }
        sql.push_str(" WHERE ");
        for (i, w) in self.wheres.iter().enumerate() {
            if i > 0 {
                sql.push(' ');
                sql.push_str(w.boolean);
                sql.push(' ');
            }
            let qcol = quote_ident(self.dialect, &w.col)?;
            if let Some(is_null) = w.is_null {
                sql.push_str(&format!("{} {}", qcol, if is_null { "IS NULL" } else { "IS NOT NULL" }));
            } else if let Some(list) = &w.in_vals {
                if list.is_empty() {
                    sql.push_str("1 = 0");
                } else {
                    let phs = vec!["?"; list.len()].join(", ");
                    sql.push_str(&format!("{} IN ({})", qcol, phs));
                    params.extend(list.iter().cloned());
                }
            } else if let Some(val) = &w.val {
                let op = validate_op(&w.op)?;
                sql.push_str(&format!("{} {} ?", qcol, op));
                params.push(val.clone());
            }
        }
        Ok(())
    }

    pub fn get(&self, db: &Connection) -> Result<Vec<Row>, String> {
        let (sql, params) = self.to_select_sql()?;
        db.query(&sql, &params)
    }

    pub fn first(&self, db: &Connection) -> Result<Option<Row>, String> {
        let mut cloned = self.clone();
        cloned.limit = Some(1);
        Ok(cloned.get(db)?.into_iter().next())
    }

    pub fn count(&self, db: &Connection) -> Result<i64, String> {
        let qtable = quote_ident(self.dialect, &self.table)?;
        let mut sql = format!("SELECT COUNT(*) FROM {}", qtable);
        let mut params = Vec::new();
        self.append_where_sql(&mut sql, &mut params)?;
        db.scalar_int(&sql, &params)
    }

    pub fn insert(&self, db: &Connection, data: &[(&str, SqlValue)]) -> Result<i64, String> {
        if data.is_empty() {
            return Err("Cannot insert empty row".to_string());
        }
        let qtable = quote_ident(self.dialect, &self.table)?;
        let mut cols = Vec::with_capacity(data.len());
        let mut params = Vec::with_capacity(data.len());
        for (c, v) in data {
            cols.push(quote_ident(self.dialect, c)?);
            params.push(v.clone());
        }
        let phs = vec!["?"; cols.len()].join(", ");
        let sql = format!("INSERT INTO {} ({}) VALUES ({})", qtable, cols.join(", "), phs);
        let (_, id) = db.execute(&sql, &params)?;
        Ok(id)
    }

    pub fn upsert(
        &self,
        db: &Connection,
        data: &[(&str, SqlValue)],
        conflict_cols: &[&str],
        update_cols: &[&str],
    ) -> Result<usize, String> {
        let qtable = quote_ident(self.dialect, &self.table)?;
        let mut cols = Vec::with_capacity(data.len());
        let mut params = Vec::with_capacity(data.len());
        for (c, v) in data {
            cols.push(quote_ident(self.dialect, c)?);
            params.push(v.clone());
        }
        let mut ccols = Vec::new();
        for c in conflict_cols {
            ccols.push(quote_ident(self.dialect, c)?);
        }
        let mut ucols = Vec::new();
        for u in update_cols {
            let qu = quote_ident(self.dialect, u)?;
            ucols.push(format!("{} = excluded.{}", qu, qu));
        }
        let phs = vec!["?"; cols.len()].join(", ");
        let sql = format!(
            "INSERT INTO {} ({}) VALUES ({}) ON CONFLICT ({}) DO UPDATE SET {}",
            qtable,
            cols.join(", "),
            phs,
            ccols.join(", "),
            ucols.join(", ")
        );
        let (changes, _) = db.execute(&sql, &params)?;
        Ok(changes)
    }

    pub fn update(&self, db: &Connection, data: &[(&str, SqlValue)]) -> Result<usize, String> {
        if data.is_empty() {
            return Ok(0);
        }
        let qtable = quote_ident(self.dialect, &self.table)?;
        let mut sets = Vec::with_capacity(data.len());
        let mut params = Vec::with_capacity(data.len());
        for (c, v) in data {
            sets.push(format!("{} = ?", quote_ident(self.dialect, c)?));
            params.push(v.clone());
        }
        let mut sql = format!("UPDATE {} SET {}", qtable, sets.join(", "));
        self.append_where_sql(&mut sql, &mut params)?;
        let (changes, _) = db.execute(&sql, &params)?;
        Ok(changes)
    }

    pub fn delete(&self, db: &Connection) -> Result<usize, String> {
        let qtable = quote_ident(self.dialect, &self.table)?;
        let mut sql = format!("DELETE FROM {}", qtable);
        let mut params = Vec::new();
        self.append_where_sql(&mut sql, &mut params)?;
        let (changes, _) = db.execute(&sql, &params)?;
        Ok(changes)
    }
}

/// Fluent Schema & TableBuilder for DDL migrations.
pub struct TableBuilder {
    dialect: Dialect,
    name: String,
    columns: Vec<String>,
}

impl TableBuilder {
    pub fn new(dialect: Dialect, name: impl Into<String>) -> Self {
        Self {
            dialect,
            name: name.into(),
            columns: Vec::new(),
        }
    }

    pub fn id(&mut self) -> &mut Self {
        let col = match self.dialect {
            Dialect::Sqlite => "\"id\" INTEGER PRIMARY KEY AUTOINCREMENT".to_string(),
            Dialect::Postgres => "\"id\" BIGSERIAL PRIMARY KEY".to_string(),
            Dialect::Mysql => "`id` BIGINT AUTO_INCREMENT PRIMARY KEY".to_string(),
            Dialect::SqlServer => "[id] BIGINT IDENTITY(1,1) PRIMARY KEY".to_string(),
        };
        self.columns.push(col);
        self
    }

    pub fn string(&mut self, name: &str, nullable: bool) -> Result<&mut Self, String> {
        let q = quote_ident(self.dialect, name)?;
        self.columns.push(format!("{} TEXT{}", q, if nullable { "" } else { " NOT NULL" }));
        Ok(self)
    }

    pub fn integer(&mut self, name: &str, default: Option<i64>) -> Result<&mut Self, String> {
        let q = quote_ident(self.dialect, name)?;
        let def = default.map(|d| format!(" DEFAULT {}", d)).unwrap_or_default();
        self.columns.push(format!("{} INTEGER NOT NULL{}", q, def));
        Ok(self)
    }

    pub fn timestamps(&mut self) -> &mut Self {
        self.columns.push("\"created_at\" INTEGER NOT NULL DEFAULT (strftime('%s','now'))".to_string());
        self.columns.push("\"updated_at\" INTEGER NOT NULL DEFAULT (strftime('%s','now'))".to_string());
        self
    }

    pub fn soft_deletes(&mut self) -> &mut Self {
        self.columns.push("\"deleted_at\" INTEGER".to_string());
        self
    }

    pub fn to_create_sql(&self) -> Result<String, String> {
        let q = quote_ident(self.dialect, &self.name)?;
        Ok(format!("CREATE TABLE IF NOT EXISTS {} ({})", q, self.columns.join(", ")))
    }
}

pub struct Schema;

impl Schema {
    pub fn create(db: &Connection, table: &str, f: impl FnOnce(&mut TableBuilder) -> Result<(), String>) -> Result<(), String> {
        let mut tb = TableBuilder::new(Dialect::Sqlite, table);
        f(&mut tb)?;
        db.exec(&tb.to_create_sql()?)
    }

    pub fn drop_if_exists(db: &Connection, table: &str) -> Result<(), String> {
        let q = quote_ident(Dialect::Sqlite, table)?;
        db.exec(&format!("DROP TABLE IF EXISTS {}", q))
    }
}

/// Migration runner tracking applied batches in `_lyn_migrations`.
pub struct Migration {
    pub name: String,
    pub up_sql: String,
    pub down_sql: String,
}

pub struct Migrator {
    migrations: Vec<Migration>,
}

impl Default for Migrator {
    fn default() -> Self {
        Self::new()
    }
}

impl Migrator {
    pub fn new() -> Self {
        Self { migrations: Vec::new() }
    }

    pub fn add(&mut self, name: impl Into<String>, up_sql: impl Into<String>, down_sql: impl Into<String>) {
        self.migrations.push(Migration {
            name: name.into(),
            up_sql: up_sql.into(),
            down_sql: down_sql.into(),
        });
    }

    /// The `.sql` files of a folder, in the order of their names. What follows a line `-- down` undoes the migration.
    pub fn from_dir(dir: impl AsRef<std::path::Path>) -> Result<Self, String> {
        let dir = dir.as_ref();
        let mut m = Self::new();
        let mut files: Vec<std::path::PathBuf> = match std::fs::read_dir(dir) {
            Ok(rd) => rd.flatten().map(|e| e.path()).filter(|p| p.extension().is_some_and(|x| x == "sql")).collect(),
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Ok(m),
            Err(e) => return Err(format!("{}: {}", dir.display(), e)),
        };
        files.sort();
        for f in files {
            let sql = std::fs::read_to_string(&f).map_err(|e| format!("{}: {}", f.display(), e))?;
            let mut up = String::new();
            let mut down = String::new();
            let mut undo = false;
            for line in sql.lines() {
                if line.trim().eq_ignore_ascii_case("-- down") {
                    undo = true;
                    continue;
                }
                let to = if undo { &mut down } else { &mut up };
                to.push_str(line);
                to.push('\n');
            }
            m.add(f.file_stem().unwrap_or_default().to_string_lossy(), up, down);
        }
        Ok(m)
    }

    pub fn is_empty(&self) -> bool {
        self.migrations.is_empty()
    }

    pub fn ensure_table(db: &Connection) -> Result<(), String> {
        db.exec(
            "CREATE TABLE IF NOT EXISTS _lyn_migrations (name TEXT PRIMARY KEY, batch INTEGER NOT NULL, ran_at INTEGER NOT NULL DEFAULT (strftime('%s','now')));",
        )
    }

    pub fn status(&self, db: &Connection) -> Result<Vec<(String, bool, i64)>, String> {
        Self::ensure_table(db)?;
        let rows = db.query("SELECT name, batch FROM _lyn_migrations", &[])?;
        let mut applied = BTreeMap::new();
        for r in rows {
            if let (Some(SqlValue::Text(n)), Some(SqlValue::Int(b))) = (r.get("name"), r.get("batch")) {
                applied.insert(n.clone(), *b);
            }
        }
        Ok(self
            .migrations
            .iter()
            .map(|m| match applied.get(&m.name) {
                Some(&b) => (m.name.clone(), true, b),
                None => (m.name.clone(), false, 0),
            })
            .collect())
    }

    pub fn migrate(&self, db: &Connection) -> Result<Vec<String>, String> {
        Self::ensure_table(db)?;
        let next_batch = db.scalar_int("SELECT COALESCE(MAX(batch), 0) + 1 FROM _lyn_migrations", &[])?;
        let applied: BTreeSet<String> = db
            .query("SELECT name FROM _lyn_migrations", &[])?
            .into_iter()
            .filter_map(|r| match r.get("name") {
                Some(SqlValue::Text(s)) => Some(s.clone()),
                _ => None,
            })
            .collect();

        let mut ran = Vec::new();
        for m in &self.migrations {
            if applied.contains(&m.name) {
                continue;
            }
            db.transaction(true, |c| {
                c.exec(&m.up_sql).map_err(|e| format!("{}: {}", m.name, e))?;
                c.execute(
                    "INSERT INTO _lyn_migrations (name, batch) VALUES (?, ?)",
                    &[SqlValue::from(m.name.as_str()), SqlValue::Int(next_batch)],
                )?;
                Ok(())
            })?;
            ran.push(m.name.clone());
        }
        Ok(ran)
    }

    pub fn rollback(&self, db: &Connection) -> Result<Vec<String>, String> {
        Self::ensure_table(db)?;
        let max_batch = db.scalar_int("SELECT COALESCE(MAX(batch), 0) FROM _lyn_migrations", &[])?;
        if max_batch == 0 {
            return Ok(Vec::new());
        }
        let rows = db.query(
            "SELECT name FROM _lyn_migrations WHERE batch = ? ORDER BY name DESC",
            &[SqlValue::Int(max_batch)],
        )?;
        let mut rolled = Vec::new();
        for r in rows {
            if let Some(SqlValue::Text(name)) = r.get("name") {
                let Some(m) = self.migrations.iter().find(|x| &x.name == name) else {
                    return Err(format!("{}: its file is gone, so it can't be rolled back", name));
                };
                {
                    if m.down_sql.trim().is_empty() {
                        return Err(format!("{}: it says nothing after a line `-- down`, so it can't be rolled back", name));
                    }
                    db.transaction(true, |c| {
                        c.exec(&m.down_sql).map_err(|e| format!("{}: {}", m.name, e))?;
                        c.execute("DELETE FROM _lyn_migrations WHERE name = ?", &[SqlValue::from(name.as_str())])?;
                        Ok(())
                    })?;
                    rolled.push(name.clone());
                }
            }
        }
        Ok(rolled)
    }
}

/// ActiveRecord-style Model repository with fail-closed mass assignment (H-21), hidden fields,
/// soft deletes, `find_or_fail()` -> 404 `RpcError`, and N+1-free batched eager loading.
#[derive(Debug, Clone)]
pub struct ModelRepo {
    pub table: String,
    pub primary_key: String,
    /// Allow-list of mass-assignable columns (normalized trim + lowercase). Empty => mass assignment closed (H-21)!
    pub fillable: Vec<String>,
    /// Explicitly guarded columns (normalized trim + lowercase). Default: `["*"]`.
    pub guarded: Vec<String>,
    /// Columns stripped from JSON serialization (e.g. `password_hash`).
    pub hidden: Vec<String>,
    pub soft_deletes: bool,
}

impl ModelRepo {
    pub fn new(table: impl Into<String>) -> Self {
        Self {
            table: table.into(),
            primary_key: "id".to_string(),
            fillable: Vec::new(),
            guarded: vec!["*".to_string()], // H-21: Default-closed mass assignment
            hidden: Vec::new(),
            soft_deletes: false,
        }
    }

    pub fn fillable(mut self, cols: &[&str]) -> Self {
        self.fillable = cols.iter().map(|s| s.trim().to_ascii_lowercase()).collect();
        self.guarded.clear();
        self
    }

    pub fn hidden(mut self, cols: &[&str]) -> Self {
        self.hidden = cols.iter().map(|s| s.trim().to_ascii_lowercase()).collect();
        self
    }

    pub fn with_soft_deletes(mut self) -> Self {
        self.soft_deletes = true;
        self
    }

    pub fn is_mass_assignable(&self, col: &str) -> bool {
        let norm = col.trim().to_ascii_lowercase();
        if self.guarded.iter().any(|g| g == "*" || g.trim().to_ascii_lowercase() == norm) {
            return false;
        }
        if self.fillable.is_empty() {
            return false;
        }
        self.fillable.iter().any(|f| f == &norm)
    }

    /// Filters an input map through `fillable`/`guarded` rules (H-21).
    pub fn filter_attributes<'a>(&self, attrs: &'a [(&'a str, SqlValue)]) -> Vec<(&'a str, SqlValue)> {
        attrs
            .iter()
            .filter(|(k, _)| self.is_mass_assignable(k))
            .cloned()
            .collect()
    }

    pub fn create(&self, db: &Connection, attrs: &[(&str, SqlValue)]) -> Result<i64, String> {
        let allowed = self.filter_attributes(attrs);
        if allowed.is_empty() {
            return Err("No mass-assignable attributes provided (check ModelRepo::fillable)".to_string());
        }
        QueryBuilder::table(&self.table).insert(db, &allowed)
    }

    pub fn find(&self, db: &Connection, id: i64) -> Result<Option<Row>, String> {
        let mut q = QueryBuilder::table(&self.table).where_eq(&self.primary_key, id);
        if self.soft_deletes {
            q = q.where_null("deleted_at");
        }
        q.first(db)
    }

    pub fn find_or_fail(&self, db: &Connection, id: i64) -> Result<Row, RpcError> {
        match self.find(db, id) {
            Ok(Some(row)) => Ok(row),
            Ok(None) => Err(RpcError::not_found(format!("{} #{} not found", self.table, id))),
            Err(e) => Err(RpcError::internal(e)),
        }
    }

    pub fn delete_by_id(&self, db: &Connection, id: i64) -> Result<usize, String> {
        if self.soft_deletes {
            let now = crate::http::middleware::now_unix() as i64;
            QueryBuilder::table(&self.table)
                .where_eq(&self.primary_key, id)
                .update(db, &[("deleted_at", SqlValue::Int(now))])
        } else {
            QueryBuilder::table(&self.table)
                .where_eq(&self.primary_key, id)
                .delete(db)
        }
    }

    pub fn to_public_json(&self, row: &Row) -> Json {
        let mut obj = Json::object();
        for (k, v) in row {
            if self.hidden.iter().any(|h| h == &k.to_ascii_lowercase()) {
                continue;
            }
            obj.insert(k.clone(), v.to_json());
        }
        obj
    }

    /// N+1-free batched `has_many` eager loader: loads all child rows in a single `WHERE fk IN (...)` query!
    pub fn eager_load_has_many(
        db: &Connection,
        parents: &[Row],
        parent_key: &str,
        child_table: &str,
        foreign_key: &str,
    ) -> Result<Vec<Json>, String> {
        let ids: Vec<SqlValue> = parents
            .iter()
            .filter_map(|p| p.get(parent_key).cloned())
            .collect();
        let children = if ids.is_empty() {
            Vec::new()
        } else {
            QueryBuilder::table(child_table).where_in(foreign_key, ids).get(db)?
        };
        let mut grouped: BTreeMap<String, Vec<Json>> = BTreeMap::new();
        for ch in children {
            let fk_str = ch.get(foreign_key).map(|v| v.to_json().to_string_value()).unwrap_or_default();
            grouped.entry(fk_str).or_default().push(row_to_json(&ch));
        }
        Ok(parents
            .iter()
            .map(|p| {
                let mut pj = row_to_json(p);
                let pk_str = p.get(parent_key).map(|v| v.to_json().to_string_value()).unwrap_or_default();
                let list = grouped.get(&pk_str).cloned().unwrap_or_default();
                pj.insert(child_table, Json::Array(list));
                pj
            })
            .collect())
    }
}

#[cfg(all(test, feature = "sqlite"))]
mod tests {
    use super::*;

    #[test]
    fn query_builder_rejects_bad_idents_and_ops() {
        assert!(validate_ident("users").is_ok());
        assert!(validate_ident("users; DROP TABLE x").is_err());
        assert!(validate_ident("a\0b").is_err());
        assert!(validate_op("=").is_ok());
        assert!(validate_op("OR 1=1 --").is_err());
    }

    #[test]
    fn model_repo_mass_assignment_hidden_soft_deletes_and_eager_loading() {
        let db = Connection::open_memory().unwrap();
        Schema::create(&db, "users", |t| {
            t.id();
            t.string("name", false)?;
            t.string("role", false)?;
            t.string("password_hash", false)?;
            t.soft_deletes();
            Ok(())
        })
        .unwrap();

        // Default closed (H-21)
        let closed = ModelRepo::new("users");
        assert!(!closed.is_mass_assignable("role"));
        assert!(closed.create(&db, &[("role", SqlValue::from("admin"))]).is_err());

        let repo = ModelRepo::new("users")
            .fillable(&["name", "password_hash"])
            .hidden(&["password_hash"])
            .with_soft_deletes();
        // `role` is NOT fillable even with whitespace/case tricks
        assert!(!repo.is_mass_assignable(" ROLE "));
        db.execute(
            "INSERT INTO users (name, role, password_hash) VALUES (?, ?, ?)",
            &[SqlValue::from("Ada"), SqlValue::from("member"), SqlValue::from("hash123")],
        )
        .unwrap();
        let row = repo.find_or_fail(&db, 1).unwrap();
        let pub_json = repo.to_public_json(&row);
        assert!(pub_json.get("password_hash").is_none());
        assert_eq!(pub_json.get("name").and_then(Json::as_str), Some("Ada"));

        // What the database says is for the log
        let broken = ModelRepo::new("nowhere").find_or_fail(&db, 1).unwrap_err();
        assert!(broken.status == 500 && !broken.user_facing, "{broken:?}");

        repo.delete_by_id(&db, 1).unwrap();
        assert_eq!(repo.find_or_fail(&db, 1).unwrap_err().status, 404);
    }
}
