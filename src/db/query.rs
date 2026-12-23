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

/// A column with its table (`notes.title`) or without (H-22).
fn quote_column(dialect: Dialect, name: &str) -> Result<String, String> {
    match name.split_once('.') {
        Some((t, c)) => Ok(format!("{}.{}", quote_ident(dialect, t)?, quote_ident(dialect, c)?)),
        None => quote_ident(dialect, name),
    }
}

/// `name as other`, in two.
fn aliased(name: &str) -> (&str, Option<&str>) {
    let words: Vec<&str> = name.split_whitespace().collect();
    match words.as_slice() {
        [a, as_, b] if as_.eq_ignore_ascii_case("as") => (a, Some(b)),
        _ => (name, None),
    }
}

/// What can be selected: `title`, `notes.title`, `notes.*`, `users.name as author`.
fn quote_selected(dialect: Dialect, name: &str) -> Result<String, String> {
    let (col, other) = aliased(name);
    let q = match col.strip_suffix(".*") {
        Some(t) => format!("{}.*", quote_ident(dialect, t)?),
        None if col == "*" => "*".to_string(),
        None => quote_column(dialect, col)?,
    };
    Ok(match other {
        Some(o) => format!("{} AS {}", q, quote_ident(dialect, o)?),
        None => q,
    })
}

/// A table, or `users as authors`.
fn quote_table(dialect: Dialect, name: &str) -> Result<String, String> {
    let (t, other) = aliased(name);
    Ok(match other {
        Some(o) => format!("{} AS {}", quote_ident(dialect, t)?, quote_ident(dialect, o)?),
        None => quote_ident(dialect, t)?,
    })
}

#[derive(Debug, Clone)]
enum Cond {
    Op(String, String, SqlValue),
    /// `true`: in none of them
    In(String, Vec<SqlValue>, bool),
    /// `true`: null
    Null(String, bool),
    Group(Vec<(&'static str, Cond)>),
}

#[derive(Debug, Clone)]
struct Join {
    left: bool,
    table: String,
    a: String,
    op: String,
    b: String,
}

/// What is computed of a group of rows: the function, its column, and the name of the answer.
#[derive(Debug, Clone)]
struct Aggregate {
    f: &'static str,
    col: String,
    name: String,
}

#[derive(Debug, Clone)]
pub struct QueryBuilder {
    dialect: Dialect,
    table: String,
    columns: Vec<String>,
    distinct: bool,
    aggregates: Vec<Aggregate>,
    joins: Vec<Join>,
    /// What holds for every row whatever `where` and `or_where` say: a model's soft deletes
    always: Option<Box<Cond>>,
    wheres: Vec<(&'static str, Cond)>,
    groups: Vec<String>,
    havings: Vec<(String, String, SqlValue)>,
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
            distinct: false,
            aggregates: Vec::new(),
            joins: Vec::new(),
            always: None,
            wheres: Vec::new(),
            groups: Vec::new(),
            havings: Vec::new(),
            orders: Vec::new(),
            limit: None,
            offset: None,
            lock_for_update: false,
        }
    }

    /// `title`, `notes.title`, `notes.*` or `users.name as author`.
    pub fn select(mut self, cols: &[&str]) -> Self {
        self.columns = cols.iter().map(|s| (*s).to_string()).collect();
        self
    }

    /// Each row once.
    pub fn distinct(mut self) -> Self {
        self.distinct = true;
        self
    }

    /// The rows of another table that belong to each row: `.join("users", "users.id", "=", "notes.user_id")`. Rows without
    /// one are left out.
    pub fn join(self, table: &str, a: &str, op: &str, b: &str) -> Self {
        self.joined(false, table, a, op, b)
    }

    /// As `join`, and rows without one stay, with nulls.
    pub fn left_join(self, table: &str, a: &str, op: &str, b: &str) -> Self {
        self.joined(true, table, a, op, b)
    }

    fn joined(mut self, left: bool, table: &str, a: &str, op: &str, b: &str) -> Self {
        self.joins.push(Join { left, table: table.into(), a: a.into(), op: op.into(), b: b.into() });
        self
    }

    pub fn where_eq(self, col: &str, val: impl Into<SqlValue>) -> Self {
        self.where_op(col, "=", val)
    }

    fn cond(mut self, how: &'static str, c: Cond) -> Self {
        self.wheres.push((how, c));
        self
    }

    pub fn where_op(self, col: &str, op: &str, val: impl Into<SqlValue>) -> Self {
        self.cond("AND", Cond::Op(col.into(), op.into(), val.into()))
    }

    pub fn or_where(self, col: &str, op: &str, val: impl Into<SqlValue>) -> Self {
        self.cond("OR", Cond::Op(col.into(), op.into(), val.into()))
    }

    pub fn where_in(self, col: &str, vals: Vec<SqlValue>) -> Self {
        self.cond("AND", Cond::In(col.into(), vals, false))
    }

    pub fn where_not_in(self, col: &str, vals: Vec<SqlValue>) -> Self {
        self.cond("AND", Cond::In(col.into(), vals, true))
    }

    pub fn where_null(self, col: &str) -> Self {
        self.cond("AND", Cond::Null(col.into(), true))
    }

    pub fn where_not_null(self, col: &str) -> Self {
        self.cond("AND", Cond::Null(col.into(), false))
    }

    /// Conditions in parentheses: `.where_group(|q| q.where_eq("a", 1).or_where("b", "=", 2))`. Only the `where` calls of
    /// the closure count. A group without any asks nothing.
    pub fn where_group(self, f: impl FnOnce(QueryBuilder) -> QueryBuilder) -> Self {
        self.group("AND", f)
    }

    pub fn or_where_group(self, f: impl FnOnce(QueryBuilder) -> QueryBuilder) -> Self {
        self.group("OR", f)
    }

    fn group(self, how: &'static str, f: impl FnOnce(QueryBuilder) -> QueryBuilder) -> Self {
        let inside = f(QueryBuilder::with_dialect(self.dialect, self.table.clone())).wheres;
        if inside.is_empty() { self } else { self.cond(how, Cond::Group(inside)) }
    }

    /// One row for all that have the same values here.
    pub fn group_by(mut self, cols: &[&str]) -> Self {
        self.groups = cols.iter().map(|s| (*s).to_string()).collect();
        self
    }

    fn aggregate(mut self, f: &'static str, col: &str, name: &str) -> Self {
        self.aggregates.push(Aggregate { f, col: col.into(), name: name.into() });
        self
    }

    /// How many rows, under the name `name`.
    pub fn select_count(self, name: &str) -> Self {
        self.aggregate("COUNT", "*", name)
    }

    pub fn select_sum(self, col: &str, name: &str) -> Self {
        self.aggregate("SUM", col, name)
    }

    pub fn select_avg(self, col: &str, name: &str) -> Self {
        self.aggregate("AVG", col, name)
    }

    pub fn select_min(self, col: &str, name: &str) -> Self {
        self.aggregate("MIN", col, name)
    }

    pub fn select_max(self, col: &str, name: &str) -> Self {
        self.aggregate("MAX", col, name)
    }

    /// Of the groups: the name of a count or sum of the query, or a column of `group_by`.
    pub fn having(mut self, name: &str, op: &str, val: impl Into<SqlValue>) -> Self {
        self.havings.push((name.into(), op.into(), val.into()));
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

    fn aggregate_sql(&self, a: &Aggregate) -> Result<String, String> {
        let col = if a.col == "*" { "*".to_string() } else { quote_column(self.dialect, &a.col)? };
        Ok(format!("{}({})", a.f, col))
    }

    pub fn to_select_sql(&self) -> Result<(String, Vec<SqlValue>), String> {
        let mut parts = Vec::new();
        for c in &self.columns {
            parts.push(quote_selected(self.dialect, c)?);
        }
        for a in &self.aggregates {
            parts.push(format!("{} AS {}", self.aggregate_sql(a)?, quote_ident(self.dialect, &a.name)?));
        }
        let cols_sql = if parts.is_empty() { "*".to_string() } else { parts.join(", ") };
        let mut params = Vec::new();
        let mut sql = format!("SELECT {}{}", if self.distinct { "DISTINCT " } else { "" }, cols_sql);
        self.append_from_sql(&mut sql, &mut params)?;

        if !self.orders.is_empty() {
            sql.push_str(" ORDER BY ");
            for (i, (col, dir)) in self.orders.iter().enumerate() {
                if i > 0 {
                    sql.push_str(", ");
                }
                sql.push_str(&quote_column(self.dialect, col)?);
                sql.push(' ');
                sql.push_str(dir);
            }
        }
        if let Some(lim) = self.limit {
            sql.push_str(&format!(" LIMIT {}", lim));
        } else if self.offset.is_some() && self.dialect == Dialect::Sqlite {
            sql.push_str(" LIMIT -1"); // (SQLite has no OFFSET without it)
        }
        if let Some(off) = self.offset {
            sql.push_str(&format!(" OFFSET {}", off));
        }
        if self.lock_for_update && matches!(self.dialect, Dialect::Postgres | Dialect::Mysql) {
            sql.push_str(" FOR UPDATE");
        }
        Ok((sql, params))
    }

    /// From ` FROM` to ` HAVING ...`.
    fn append_from_sql(&self, sql: &mut String, params: &mut Vec<SqlValue>) -> Result<(), String> {
        sql.push_str(&format!(" FROM {}", quote_table(self.dialect, &self.table)?));
        for j in &self.joins {
            let op = validate_op(&j.op)?;
            let (a, b) = (quote_column(self.dialect, &j.a)?, quote_column(self.dialect, &j.b)?);
            sql.push_str(&format!(" {}JOIN {} ON {} {} {}", if j.left { "LEFT " } else { "" }, quote_table(self.dialect, &j.table)?, a, op, b));
        }
        self.append_where_sql(sql, params)?;
        if !self.groups.is_empty() {
            let cols: Result<Vec<String>, String> = self.groups.iter().map(|c| quote_column(self.dialect, c)).collect();
            sql.push_str(&format!(" GROUP BY {}", cols?.join(", ")));
        }
        for (i, (name, op, val)) in self.havings.iter().enumerate() {
            // (not every database knows the names of the answers here)
            let what = match self.aggregates.iter().find(|a| a.name == *name) {
                Some(a) => self.aggregate_sql(a)?,
                None => quote_column(self.dialect, name)?,
            };
            sql.push_str(&format!(" {} {} {} ?", if i == 0 { "HAVING" } else { "AND" }, what, validate_op(op)?));
            params.push(val.clone());
        }
        Ok(())
    }

    fn append_where_sql(&self, sql: &mut String, params: &mut Vec<SqlValue>) -> Result<(), String> {
        // (in brackets, or an `or_where` would be beside what always holds)
        let own = match self.wheres.as_slice() {
            [] => None,
            [(_, one)] => Some(one.clone()),
            all => Some(Cond::Group(all.to_vec())),
        };
        let list = match &self.always {
            None => self.wheres.clone(),
            Some(c) => [Some((**c).clone()), own].into_iter().flatten().map(|c| ("AND", c)).collect(),
        };
        if !list.is_empty() {
            sql.push_str(" WHERE ");
            self.append_conds(&list, sql, params)?;
        }
        Ok(())
    }

    fn append_conds(&self, list: &[(&'static str, Cond)], sql: &mut String, params: &mut Vec<SqlValue>) -> Result<(), String> {
        for (i, (how, c)) in list.iter().enumerate() {
            if i > 0 {
                sql.push_str(&format!(" {} ", how));
            }
            match c {
                Cond::Null(col, null) => sql.push_str(&format!("{} {}", quote_column(self.dialect, col)?, if *null { "IS NULL" } else { "IS NOT NULL" })),
                Cond::In(col, vals, not) => {
                    let q = quote_column(self.dialect, col)?;
                    if vals.is_empty() {
                        sql.push_str(if *not { "1 = 1" } else { "1 = 0" });
                    } else {
                        sql.push_str(&format!("{} {}IN ({})", q, if *not { "NOT " } else { "" }, vec!["?"; vals.len()].join(", ")));
                        params.extend(vals.iter().cloned());
                    }
                }
                Cond::Op(col, op, val) => {
                    sql.push_str(&format!("{} {} ?", quote_column(self.dialect, col)?, validate_op(op)?));
                    params.push(val.clone());
                }
                Cond::Group(inside) => {
                    sql.push('(');
                    self.append_conds(inside, sql, params)?;
                    sql.push(')');
                }
            }
        }
        Ok(())
    }

    /// `update` and `delete` change the rows that the `where` calls name, of one table. Anything else that the query says
    /// would be left out without a word, and more rows changed than meant.
    fn only_where(&self, what: &str) -> Result<(), String> {
        let extra = !self.joins.is_empty() || !self.groups.is_empty() || !self.havings.is_empty() || !self.orders.is_empty() || self.limit.is_some() || self.offset.is_some();
        if extra {
            return Err(format!("{}() takes the rows of `where` in one table, and no join, group_by, order_by, limit or offset: get the ids first, then where_in(\"id\", ids)", what));
        }
        Ok(())
    }

    pub fn get(&self, db: &Connection) -> Result<Vec<Row>, String> {
        let (sql, params) = self.to_select_sql()?;
        db.query(&sql, &params)
    }

    /// The rows as values of a type: a struct of a `.lynrs` file gets the columns named as its fields.
    pub fn get_as<T: crate::native::rt::FromJson>(&self, db: &Connection) -> Result<Vec<T>, String> {
        let (sql, params) = self.to_select_sql()?;
        db.select(&sql, &params)
    }

    pub fn first(&self, db: &Connection) -> Result<Option<Row>, String> {
        Ok(self.clone().limit(1).get(db)?.into_iter().next())
    }

    /// One column of every row.
    pub fn pluck(&self, db: &Connection, col: &str) -> Result<Vec<SqlValue>, String> {
        let mut q = self.clone();
        // (what is computed stays, for `having` and `order_by`)
        q.columns = if self.aggregates.iter().any(|a| a.name == col) { vec![] } else { vec![format!("{} as lyn_value", aliased(col).0)] };
        let name = if q.columns.is_empty() { col } else { "lyn_value" };
        Ok(q.get(db)?.into_iter().filter_map(|mut r| r.remove(name)).collect())
    }

    /// One column of the first row.
    pub fn value(&self, db: &Connection, col: &str) -> Result<Option<SqlValue>, String> {
        Ok(self.clone().limit(1).pluck(db, col)?.into_iter().next())
    }

    pub fn exists(&self, db: &Connection) -> Result<bool, String> {
        Ok(self.first(db)?.is_some())
    }

    /// How many rows the query has, without its `limit` and `offset`.
    pub fn count(&self, db: &Connection) -> Result<i64, String> {
        let mut params = Vec::new();
        let sql = if self.groups.is_empty() && !self.distinct {
            let mut sql = "SELECT COUNT(*)".to_string();
            self.append_from_sql(&mut sql, &mut params)?;
            sql
        } else {
            let mut q = self.clone();
            (q.limit, q.offset) = (None, None);
            q.orders.clear();
            if q.columns.is_empty() && q.aggregates.is_empty() && !q.distinct {
                q = q.select_count("lyn_count");
            }
            let (inside, p) = q.to_select_sql()?;
            params = p;
            format!("SELECT COUNT(*) FROM ({}) AS lyn_rows", inside)
        };
        db.scalar_int(&sql, &params)
    }

    fn computed(&self, db: &Connection, f: &'static str, col: &str) -> Result<SqlValue, String> {
        if !self.groups.is_empty() {
            return Err("with group_by, use select_sum() and the like: there is one answer for each group".into());
        }
        let mut q = self.clone().aggregate(f, col, "lyn_value");
        q.columns.clear();
        q.orders.clear();
        Ok(q.first(db)?.and_then(|mut r| r.remove("lyn_value")).unwrap_or(SqlValue::Null))
    }

    /// The sum of a column; 0 when there are no rows.
    pub fn sum(&self, db: &Connection, col: &str) -> Result<SqlValue, String> {
        Ok(match self.computed(db, "SUM", col)? {
            SqlValue::Null => SqlValue::Int(0),
            v => v,
        })
    }

    /// `Null` when there are no rows, as for `min` and `max`.
    pub fn avg(&self, db: &Connection, col: &str) -> Result<SqlValue, String> {
        self.computed(db, "AVG", col)
    }

    pub fn min(&self, db: &Connection, col: &str) -> Result<SqlValue, String> {
        self.computed(db, "MIN", col)
    }

    pub fn max(&self, db: &Connection, col: &str) -> Result<SqlValue, String> {
        self.computed(db, "MAX", col)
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
        self.only_where("update")?;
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
        self.only_where("delete")?;
        let qtable = quote_ident(self.dialect, &self.table)?;
        let mut sql = format!("DELETE FROM {}", qtable);
        let mut params = Vec::new();
        self.append_where_sql(&mut sql, &mut params)?;
        let (changes, _) = db.execute(&sql, &params)?;
        Ok(changes)
    }
}

/// A column that `TableBuilder` makes. It can't be null unless `nullable()` says so.
#[derive(Debug, Clone)]
pub struct Column {
    name: String,
    kind: ColumnKind,
    nullable: bool,
    unique: bool,
    default: Option<SqlValue>,
    references: Option<(String, String)>,
    on_delete: Option<&'static str>,
    problem: Option<String>,
}

#[derive(Debug, Clone, Copy, PartialEq)]
enum ColumnKind {
    Text,
    Varchar(u32),
    Integer,
    Float,
    Decimal(u8, u8),
    Boolean,
    Date,
    Json,
    Blob,
}

impl Column {
    pub fn nullable(&mut self) -> &mut Self {
        self.nullable = true;
        self
    }
    /// No two rows have the same value.
    pub fn unique(&mut self) -> &mut Self {
        self.unique = true;
        self
    }
    pub fn default(&mut self, v: impl Into<SqlValue>) -> &mut Self {
        self.default = Some(v.into());
        self
    }
    /// A row of another table must have this value: `.references("users", "id")`.
    pub fn references(&mut self, table: &str, column: &str) -> &mut Self {
        self.references = Some((table.into(), column.into()));
        self
    }
    /// What happens to this row when the one it refers to is deleted: `cascade` deletes it, `set null` empties the column,
    /// `restrict` refuses the deletion.
    pub fn on_delete(&mut self, what: &str) -> &mut Self {
        self.on_delete = match what.trim().to_ascii_lowercase().as_str() {
            "cascade" => Some("CASCADE"),
            "set null" => Some("SET NULL"),
            "restrict" => Some("RESTRICT"),
            _ => {
                self.problem = Some(format!("on_delete({:?}) on {}: it can be \"cascade\", \"set null\" or \"restrict\"", what, self.name));
                None
            }
        };
        self
    }

    fn to_sql(&self, d: Dialect) -> Result<String, String> {
        if let Some(p) = &self.problem {
            return Err(p.clone());
        }
        let q = quote_ident(d, &self.name)?;
        let lite = d == Dialect::Sqlite;
        let ty = match self.kind {
            ColumnKind::Varchar(n) if !lite => format!("VARCHAR({})", n),
            ColumnKind::Text | ColumnKind::Varchar(_) | ColumnKind::Date => "TEXT".to_string(),
            ColumnKind::Json => if d == Dialect::Postgres { "JSONB" } else { "TEXT" }.to_string(),
            ColumnKind::Integer => if lite { "INTEGER" } else { "BIGINT" }.to_string(),
            ColumnKind::Float => if d == Dialect::Postgres { "DOUBLE PRECISION" } else { "REAL" }.to_string(),
            ColumnKind::Decimal(p, s) => format!("DECIMAL({}, {})", p, s),
            ColumnKind::Boolean => "INTEGER".to_string(),
            ColumnKind::Blob => if d == Dialect::Postgres { "BYTEA" } else { "BLOB" }.to_string(),
        };
        let mut sql = format!("{} {}{}", q, ty, if self.nullable { "" } else { " NOT NULL" });
        if let Some(v) = &self.default {
            sql.push_str(" DEFAULT ");
            sql.push_str(&match v {
                SqlValue::Null => "NULL".to_string(),
                SqlValue::Int(n) => n.to_string(),
                SqlValue::Float(f) if f.is_finite() => format!("{:?}", f),
                SqlValue::Text(s) if !s.contains('\0') => format!("'{}'", s.replace('\'', "''")),
                _ => return Err(format!("The default of {} can't be written in SQL", self.name)),
            });
        }
        if self.unique {
            sql.push_str(" UNIQUE");
        }
        // SQLite takes any value in any column, unless it is told to look
        match self.kind {
            ColumnKind::Varchar(n) if lite => sql.push_str(&format!(" CHECK (length({}) <= {})", q, n)),
            ColumnKind::Boolean => sql.push_str(&format!(" CHECK ({} IN (0, 1))", q)),
            _ => {}
        }
        if let Some((t, c)) = &self.references {
            sql.push_str(&format!(" REFERENCES {} ({})", quote_ident(d, t)?, quote_ident(d, c)?));
            if let Some(what) = self.on_delete {
                if what == "SET NULL" && !self.nullable {
                    return Err(format!("on_delete(\"set null\") on {}: it must be nullable()", self.name));
                }
                sql.push_str(&format!(" ON DELETE {}", what));
            }
        } else if self.on_delete.is_some() {
            return Err(format!("on_delete() on {}: say what it refers to with references()", self.name));
        }
        Ok(sql)
    }
}

#[derive(Debug)]
enum Part {
    Sql(String),
    Column(Column),
}

/// Fluent Schema & TableBuilder for DDL migrations.
pub struct TableBuilder {
    dialect: Dialect,
    name: String,
    columns: Vec<Part>,
    /// The columns of each index, and whether they are unique together
    indexes: Vec<(Vec<String>, bool)>,
}

impl TableBuilder {
    pub fn new(dialect: Dialect, name: impl Into<String>) -> Self {
        Self {
            dialect,
            name: name.into(),
            columns: Vec::new(),
            indexes: Vec::new(),
        }
    }

    fn column(&mut self, name: &str, kind: ColumnKind) -> &mut Column {
        self.columns.push(Part::Column(Column { name: name.into(), kind, nullable: false, unique: false, default: None, references: None, on_delete: None, problem: None }));
        match self.columns.last_mut() {
            Some(Part::Column(c)) => c,
            _ => unreachable!(),
        }
    }

    pub fn text(&mut self, name: &str) -> &mut Column {
        self.column(name, ColumnKind::Text)
    }
    /// Text of at most `max` characters.
    pub fn varchar(&mut self, name: &str, max: u32) -> &mut Column {
        self.column(name, ColumnKind::Varchar(max))
    }
    pub fn int(&mut self, name: &str) -> &mut Column {
        self.column(name, ColumnKind::Integer)
    }
    pub fn float(&mut self, name: &str) -> &mut Column {
        self.column(name, ColumnKind::Float)
    }
    /// SQLite keeps it as a float: for money, count cents in an `int`.
    pub fn decimal(&mut self, name: &str, digits: u8, after_point: u8) -> &mut Column {
        self.column(name, ColumnKind::Decimal(digits, after_point))
    }
    pub fn boolean(&mut self, name: &str) -> &mut Column {
        self.column(name, ColumnKind::Boolean)
    }
    /// A day or a time as text: `2026-12-19`.
    pub fn date(&mut self, name: &str) -> &mut Column {
        self.column(name, ColumnKind::Date)
    }
    pub fn json(&mut self, name: &str) -> &mut Column {
        self.column(name, ColumnKind::Json)
    }
    pub fn blob(&mut self, name: &str) -> &mut Column {
        self.column(name, ColumnKind::Blob)
    }
    /// The `id` of a row of another table, with an index: `t.foreign_id("user_id", "users").on_delete("cascade")`.
    pub fn foreign_id(&mut self, name: &str, table: &str) -> &mut Column {
        self.index(&[name]);
        self.column(name, ColumnKind::Integer).references(table, "id")
    }
    /// Makes looking for rows by these columns fast.
    pub fn index(&mut self, cols: &[&str]) -> &mut Self {
        self.indexes.push((cols.iter().map(|c| c.to_string()).collect(), false));
        self
    }
    /// No two rows have the same values in all of these columns.
    pub fn unique(&mut self, cols: &[&str]) -> &mut Self {
        self.indexes.push((cols.iter().map(|c| c.to_string()).collect(), true));
        self
    }

    pub fn id(&mut self) -> &mut Self {
        let col = match self.dialect {
            Dialect::Sqlite => "\"id\" INTEGER PRIMARY KEY AUTOINCREMENT".to_string(),
            Dialect::Postgres => "\"id\" BIGSERIAL PRIMARY KEY".to_string(),
            Dialect::Mysql => "`id` BIGINT AUTO_INCREMENT PRIMARY KEY".to_string(),
            Dialect::SqlServer => "[id] BIGINT IDENTITY(1,1) PRIMARY KEY".to_string(),
        };
        self.columns.push(Part::Sql(col));
        self
    }

    pub fn string(&mut self, name: &str, nullable: bool) -> Result<&mut Self, String> {
        validate_ident(name)?;
        self.text(name).nullable = nullable;
        Ok(self)
    }

    pub fn integer(&mut self, name: &str, default: Option<i64>) -> Result<&mut Self, String> {
        validate_ident(name)?;
        self.int(name).default = default.map(SqlValue::Int);
        Ok(self)
    }

    pub fn timestamps(&mut self) -> &mut Self {
        self.columns.push(Part::Sql("\"created_at\" INTEGER NOT NULL DEFAULT (strftime('%s','now'))".to_string()));
        self.columns.push(Part::Sql("\"updated_at\" INTEGER NOT NULL DEFAULT (strftime('%s','now'))".to_string()));
        self
    }

    pub fn soft_deletes(&mut self) -> &mut Self {
        self.int("deleted_at").nullable();
        self
    }

    pub fn to_create_sql(&self) -> Result<String, String> {
        let q = quote_ident(self.dialect, &self.name)?;
        let cols: Result<Vec<String>, String> = self
            .columns
            .iter()
            .map(|c| match c {
                Part::Sql(s) => Ok(s.clone()),
                Part::Column(c) => c.to_sql(self.dialect),
            })
            .collect();
        Ok(format!("CREATE TABLE IF NOT EXISTS {} ({})", q, cols?.join(", ")))
    }

    /// One statement for each index.
    pub fn to_index_sql(&self) -> Result<Vec<String>, String> {
        self.indexes
            .iter()
            .map(|(cols, unique)| {
                if cols.is_empty() {
                    return Err(format!("An index of {} without columns", self.name));
                }
                let quoted: Result<Vec<String>, String> = cols.iter().map(|c| quote_ident(self.dialect, c)).collect();
                let name = format!("{}_{}_{}", self.name, cols.join("_"), if *unique { "unique" } else { "index" });
                Ok(format!(
                    "CREATE {}INDEX IF NOT EXISTS {} ON {} ({})",
                    if *unique { "UNIQUE " } else { "" },
                    quote_ident(self.dialect, &name)?,
                    quote_ident(self.dialect, &self.name)?,
                    quoted?.join(", ")
                ))
            })
            .collect()
    }
}

pub struct Schema;

impl Schema {
    /// Makes a table with its indexes, unless it is there.
    pub fn create(db: &Connection, table: &str, f: impl FnOnce(&mut TableBuilder) -> Result<(), String>) -> Result<(), String> {
        let mut tb = TableBuilder::new(Dialect::Sqlite, table);
        f(&mut tb)?;
        let mut all = vec![tb.to_create_sql()?];
        all.extend(tb.to_index_sql()?);
        db.transaction(true, |db| all.iter().try_for_each(|sql| db.exec(sql)))
    }

    /// Adds the columns that a table doesn't have yet, and the indexes. A new column needs a default or `nullable()`, for the
    /// rows that are there.
    pub fn add(db: &Connection, table: &str, f: impl FnOnce(&mut TableBuilder) -> Result<(), String>) -> Result<(), String> {
        let mut tb = TableBuilder::new(Dialect::Sqlite, table);
        f(&mut tb)?;
        let q = quote_ident(Dialect::Sqlite, table)?;
        let indexes = tb.to_index_sql()?;
        db.transaction(true, |db| {
            let have: Vec<String> = db.query(&format!("PRAGMA table_info({})", q), &[])?.iter().filter_map(|r| r.get("name")?.as_str().map(str::to_ascii_lowercase)).collect();
            if have.is_empty() {
                return Err(format!("There is no table {}", table));
            }
            for c in &tb.columns {
                let Part::Column(c) = c else {
                    return Err("add() takes columns: id() and timestamps() come with create()".into());
                };
                if have.contains(&c.name.to_ascii_lowercase()) {
                    continue;
                }
                if !c.nullable && c.default.as_ref().is_none_or(|d| *d == SqlValue::Null) {
                    return Err(format!("{}: a new column needs default(...) or nullable(), for the rows that are there", c.name));
                }
                if c.unique {
                    return Err(format!("{}: a new column can't be unique() in SQLite: add t.unique(&[\"{}\"])", c.name, c.name));
                }
                db.exec(&format!("ALTER TABLE {} ADD COLUMN {}", q, c.to_sql(Dialect::Sqlite)?))?;
            }
            indexes.iter().try_for_each(|sql| db.exec(sql))
        })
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

/// One migration as Studio shows it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct MigrationState {
    pub name: String,
    /// The run it was part of; None while it waits
    pub batch: Option<i64>,
    /// When, in Unix seconds
    pub ran_at: Option<i64>,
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
        Ok(self.states(db)?.into_iter().map(|m| (m.name, m.batch.is_some(), m.batch.unwrap_or(0))).collect())
    }

    /// The migrations of the folder, with when each ran.
    pub fn states(&self, db: &Connection) -> Result<Vec<MigrationState>, String> {
        // (asking makes no table: without one, none ran)
        let there = !db.query("SELECT 1 FROM sqlite_master WHERE type = 'table' AND name = '_lyn_migrations'", &[])?.is_empty();
        let ran = if there { db.query("SELECT name, batch, ran_at FROM _lyn_migrations", &[])? } else { Vec::new() };
        let mut applied = BTreeMap::new();
        for r in ran {
            if let (Some(SqlValue::Text(n)), Some(SqlValue::Int(b))) = (r.get("name"), r.get("batch")) {
                applied.insert(n.clone(), (*b, r.get("ran_at").and_then(SqlValue::as_i64)));
            }
        }
        let of = |name: &str, ran: Option<(i64, Option<i64>)>| MigrationState { name: name.to_string(), batch: ran.map(|r| r.0), ran_at: ran.and_then(|r| r.1) };
        Ok(self.migrations.iter().map(|m| of(&m.name, applied.remove(&m.name))).collect())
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
            let new = db.transaction(true, |c| {
                // (another process, or a second click, may have run it since)
                if c.scalar_int("SELECT COUNT(*) FROM _lyn_migrations WHERE name = ?", &[SqlValue::from(m.name.as_str())])? > 0 {
                    return Ok(false);
                }
                c.exec(&m.up_sql)?;
                c.execute(
                    "INSERT INTO _lyn_migrations (name, batch) VALUES (?, ?)",
                    &[SqlValue::from(m.name.as_str()), SqlValue::Int(next_batch)],
                )?;
                Ok(true)
            }).map_err(|e| format!("{}: {}", m.name, e))?;
            if new {
                ran.push(m.name.clone());
            }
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
                    let undone = db.transaction(true, |c| {
                        if c.execute("DELETE FROM _lyn_migrations WHERE name = ?", &[SqlValue::from(name.as_str())])?.0 == 0 {
                            return Ok(false);
                        }
                        c.exec(&m.down_sql)?;
                        Ok(true)
                    }).map_err(|e| format!("{}: {}", m.name, e))?;
                    if undone {
                        rolled.push(name.clone());
                    }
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
    /// `updated_at` is set by `update`
    pub timestamps: bool,
    relations: Vec<(String, Relation)>,
}

#[derive(Debug, Clone)]
struct Relation {
    many: bool,
    to: ModelRepo,
    /// The column that has the id of the other row: of the other table when `many`, else of this one
    key: String,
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
            timestamps: false,
            relations: Vec::new(),
        }
    }

    /// `update` sets the column `updated_at`, as `TableBuilder::timestamps` makes it.
    pub fn with_timestamps(mut self) -> Self {
        self.timestamps = true;
        self
    }

    /// Each row has several of another model: `users.has_many("notes", &notes, "user_id")`, by that column of theirs.
    pub fn has_many(mut self, name: &str, to: &ModelRepo, key: &str) -> Self {
        self.relations.push((name.into(), Relation { many: true, to: to.clone(), key: key.into() }));
        self
    }

    /// Each row belongs to one of another model: `notes.belongs_to("user", &users, "user_id")`, by that column of its own.
    pub fn belongs_to(mut self, name: &str, to: &ModelRepo, key: &str) -> Self {
        self.relations.push((name.into(), Relation { many: false, to: to.clone(), key: key.into() }));
        self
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

    /// A query of the model's rows, without the soft-deleted ones.
    pub fn query(&self) -> QueryBuilder {
        let mut q = QueryBuilder::table(&self.table);
        q.always = self.soft_deletes.then(|| Box::new(Cond::Null("deleted_at".into(), true)));
        q
    }

    pub fn find(&self, db: &Connection, id: i64) -> Result<Option<Row>, String> {
        self.query().where_eq(&self.primary_key, id).first(db)
    }

    /// Which of the attributes differ from what the row has.
    pub fn changes<'a>(&self, row: &Row, attrs: &'a [(&'a str, SqlValue)]) -> Vec<(&'a str, SqlValue)> {
        attrs.iter().filter(|(k, v)| row.iter().find(|r| r.0.eq_ignore_ascii_case(k.trim())).is_none_or(|r| r.1 != v)).cloned().collect()
    }

    /// Changes a row by its id, as far as `fillable` allows, and gives the names of the columns that are different now.
    /// Status 404 when there is no such row.
    pub fn update(&self, db: &Connection, id: i64, attrs: &[(&str, SqlValue)]) -> Result<Vec<String>, RpcError> {
        let allowed = self.filter_attributes(attrs);
        if allowed.is_empty() {
            return Err(RpcError::internal("No mass-assignable attributes provided (check ModelRepo::fillable)"));
        }
        let mut missing = false;
        let done = db.transaction(true, |db| {
            let Some(row) = self.find(db, id)? else {
                missing = true;
                return Err("missing".into());
            };
            let changed = self.changes(&row, &allowed);
            let names: Vec<String> = changed.iter().map(|c| c.0.trim().to_string()).collect();
            if !changed.is_empty() {
                let mut set: Vec<(&str, SqlValue)> = changed.into_iter().map(|(k, v)| (k.trim(), v)).collect();
                if self.timestamps && !names.iter().any(|n| n.eq_ignore_ascii_case("updated_at")) {
                    set.push(("updated_at", SqlValue::Int(crate::http::middleware::now_unix() as i64)));
                }
                QueryBuilder::table(&self.table).where_eq(&self.primary_key, id).update(db, &set)?;
            }
            Ok(names)
        });
        done.map_err(|e| if missing { self.no_such(id) } else { RpcError::internal(e) })
    }

    fn no_such(&self, id: i64) -> RpcError {
        RpcError::not_found(format!("{} #{} not found", self.table, id))
    }

    /// Takes back a soft delete.
    pub fn restore(&self, db: &Connection, id: i64) -> Result<usize, String> {
        if !self.soft_deletes {
            return Err(format!("{} has no soft deletes", self.table));
        }
        QueryBuilder::table(&self.table).where_eq(&self.primary_key, id).update(db, &[("deleted_at", SqlValue::Null)])
    }

    /// The rows as JSON with what belongs to them: `notes.with(&db, &rows, &["user", "comments.author"])`. Each relation is
    /// one query, however many rows there are. No model's hidden columns are in it, nor soft-deleted rows.
    pub fn with(&self, db: &Connection, rows: &[Row], relations: &[&str]) -> Result<Vec<Json>, String> {
        let mut out: Vec<Json> = rows.iter().map(|r| self.to_public_json(r)).collect();
        let mut done: Vec<&str> = Vec::new();
        for path in relations {
            let name = path.split('.').next().unwrap_or("");
            if done.contains(&name) {
                continue;
            }
            done.push(name);
            let rel = &self.relations.iter().find(|r| r.0 == name).ok_or_else(|| format!("{} has no relation {:?}: declare it with has_many() or belongs_to()", self.table, name))?.1;
            let below: Vec<&str> = relations.iter().filter_map(|p| p.strip_prefix(name)?.strip_prefix('.')).collect();
            // The column here and the one there that are the same
            let (here, there) = if rel.many { (&self.primary_key, &rel.key) } else { (&rel.key, &rel.to.primary_key) };
            let mut ids: Vec<SqlValue> = Vec::new();
            for r in rows {
                let v = r.get(here).ok_or_else(|| format!("The relation {} needs the column {} of {}: select it too", name, here, self.table))?;
                if *v != SqlValue::Null && !ids.contains(v) {
                    ids.push(v.clone());
                }
            }
            let mut found: Vec<(SqlValue, Json)> = Vec::new();
            // (a statement has a limit for its values)
            for some in ids.chunks(500) {
                let theirs = rel.to.query().where_in(there, some.to_vec()).order_by(&rel.to.primary_key, "asc").get(db)?;
                let json = rel.to.with(db, &theirs, &below)?;
                found.extend(theirs.iter().map(|t| t.get(there).cloned().unwrap_or(SqlValue::Null)).zip(json));
            }
            for (row, json) in rows.iter().zip(&mut out) {
                let mut of = found.iter().filter(|f| Some(&f.0) == row.get(here)).map(|f| f.1.clone());
                let v = if rel.many { Json::Array(of.collect()) } else { of.next().unwrap_or(Json::Null) };
                json.insert(name, v);
            }
        }
        Ok(out)
    }

    pub fn find_or_fail(&self, db: &Connection, id: i64) -> Result<Row, RpcError> {
        match self.find(db, id) {
            Ok(Some(row)) => Ok(row),
            Ok(None) => Err(self.no_such(id)),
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

    /// The rows of another table for each parent, in one query. **All columns of both are in the JSON**, as no model says
    /// what is hidden: declare the relation with `has_many()` and use `with()` for what a browser gets.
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

    /// Whatever goes wrong in a migration, the message says in which one: also when only the end of its transaction finds it.
    #[test]
    fn a_migration_that_fails_is_named() {
        let db = Connection::open_memory().unwrap();
        let with = |up: &str, down: &str| {
            let mut m = Migrator::new();
            m.add("001_teas", "CREATE TABLE teas (id INTEGER PRIMARY KEY); CREATE TABLE cups (tea INTEGER REFERENCES teas(id) DEFERRABLE INITIALLY DEFERRED);", "DROP TABLE cups; DROP TABLE teas;");
            m.add("002_cups", up, down);
            m
        };
        let first = with("", "");
        assert_eq!(first.migrate(&db).unwrap(), ["001_teas", "002_cups"]);
        db.exec("DELETE FROM _lyn_migrations WHERE name = '002_cups'").unwrap();
        for (up, why) in [("INSERT INTO cups VALUES (7)", "002_cups: FOREIGN KEY constraint failed"), ("CREAT TABLE x (id)", "002_cups: near \"CREAT\": syntax error"), ("DROP TABLE _lyn_migrations", "002_cups: no such table")] {
            let e = with(up, "").migrate(&db).unwrap_err();
            assert!(e.starts_with(why), "{up}: {e}");
        }
        assert_eq!(db.scalar_int("SELECT COUNT(*) FROM cups", &[]).unwrap(), 0, "nothing of it stays");
        assert_eq!(with("SELECT 1", "").migrate(&db).unwrap(), ["002_cups"]);
        for (down, why) in [("INSERT INTO cups VALUES (7)", "002_cups: FOREIGN KEY constraint failed"), ("DROP TABLE x", "002_cups: no such table: x"), ("", "002_cups: it says nothing after")] {
            let e = with("", down).rollback(&db).unwrap_err();
            assert!(e.starts_with(why), "{down}: {e}");
        }
        assert_eq!(first.states(&db).unwrap().iter().filter(|m| m.batch.is_some()).count(), 2);
    }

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

    fn shop() -> Connection {
        let db = Connection::open_memory().unwrap();
        Schema::create(&db, "users", |t| {
            t.id();
            t.varchar("name", 10).unique();
            t.text("password_hash").default("it's secret");
            t.timestamps();
            t.soft_deletes();
            Ok(())
        })
        .unwrap();
        Schema::create(&db, "notes", |t| {
            t.id();
            t.foreign_id("user_id", "users").on_delete("cascade");
            t.text("title");
            t.boolean("done").default(false);
            t.decimal("price", 8, 2).nullable();
            t.unique(&["user_id", "title"]);
            Ok(())
        })
        .unwrap();
        db.exec("INSERT INTO users (name) VALUES ('Ada'), ('Bob'), ('Cy')").unwrap();
        db.exec("INSERT INTO notes (user_id, title, done, price) VALUES (1, 'tea', 1, 2.5), (1, 'milk', 0, 1), (2, 'tea', 0, NULL)").unwrap();
        db
    }

    #[test]
    fn joins_groups_and_parentheses() {
        let db = shop();
        let texts = |v: Vec<SqlValue>| v.iter().map(|v| v.as_str().unwrap_or("-").to_string()).collect::<Vec<_>>().join(" ");
        let notes = || QueryBuilder::table("notes").join("users", "users.id", "=", "notes.user_id");

        let rows = notes().select(&["notes.title", "users.name as author"]).where_eq("users.name", "Bob").get(&db).unwrap();
        assert_eq!((rows.len(), rows[0]["author"].as_str(), rows[0]["title"].as_str()), (1, Some("Bob"), Some("tea")));
        assert_eq!(texts(notes().order_by("notes.id", "asc").pluck(&db, "users.name").unwrap()), "Ada Ada Bob");
        let all = QueryBuilder::table("users").left_join("notes", "notes.user_id", "=", "users.id");
        assert_eq!(texts(all.order_by("users.id", "asc").order_by("notes.id", "asc").pluck(&db, "title").unwrap()), "tea milk tea -");
        let pair = QueryBuilder::table("notes as a").join("notes as b", "a.title", "=", "b.title").where_op("a.id", "<", 3).where_op("b.id", "=", 3);
        assert_eq!(pair.value(&db, "a.id").unwrap(), Some(SqlValue::Int(1)));

        // a AND (b OR c), which is not a AND b OR c
        let q = QueryBuilder::table("notes").where_eq("user_id", 2);
        let grouped = q.clone().where_group(|q| q.where_eq("title", "milk").or_where("title", "=", "tea"));
        assert!(grouped.to_select_sql().unwrap().0.ends_with(r#"WHERE "user_id" = ? AND ("title" = ? OR "title" = ?)"#));
        assert_eq!((grouped.count(&db).unwrap(), q.clone().where_eq("title", "milk").or_where("title", "=", "tea").count(&db).unwrap()), (1, 2));
        assert_eq!(q.where_group(|q| q).count(&db).unwrap(), 1);

        let per = QueryBuilder::table("notes").select(&["user_id"]).select_count("n").select_sum("price", "total").group_by(&["user_id"]);
        let rows = per.clone().order_by("n", "desc").get(&db).unwrap();
        assert_eq!((rows[0]["n"].clone(), rows[0]["total"].clone(), rows[1]["total"].clone()), (SqlValue::Int(2), SqlValue::Float(3.5), SqlValue::Null));
        assert_eq!((per.count(&db).unwrap(), per.clone().having("n", ">", 1).count(&db).unwrap()), (2, 1));
        assert_eq!(per.having("n", ">", 1).pluck(&db, "n").unwrap(), [SqlValue::Int(2)]);

        let t = QueryBuilder::table("notes");
        assert_eq!((t.sum(&db, "price").unwrap(), t.max(&db, "id").unwrap(), t.avg(&db, "done").unwrap().as_f64().map(|f| (f * 3.0).round())), (SqlValue::Float(3.5), SqlValue::Int(3), Some(1.0)));
        assert_eq!(t.clone().where_eq("id", 99).sum(&db, "price").unwrap(), SqlValue::Int(0));
        assert_eq!((t.clone().distinct().select(&["title"]).count(&db).unwrap(), t.clone().offset(1).get(&db).unwrap().len()), (2, 2));
        assert_eq!(t.clone().where_not_in("id", vec![1.into()]).where_not_null("price").count(&db).unwrap(), 1);
        assert!(t.clone().where_null("price").exists(&db).unwrap() && !t.where_eq("id", 99).exists(&db).unwrap());
    }

    /// Names can come from an address (a column to sort by): none of them may bring SQL along.
    #[test]
    fn no_name_brings_sql_along() {
        let q = || QueryBuilder::table("notes");
        let evil = ["id; DROP TABLE notes", "id) --", "a.b.c", "a as b as c", "id as \"x\"", "*", "notes.*", "", ".", "a."];
        for e in evil {
            for (what, q) in [("where", q().where_eq(e, 1)), ("in", q().where_in(e, vec![])), ("null", q().where_null(e)), ("order", q().order_by(e, "asc")), ("group", q().group_by(&[e])), ("join", q().join("users", e, "=", "users.id")), ("join to", q().join("users", "users.id", "=", e)), ("having", q().having(e, "=", 1)), ("sum", q().select_sum(e, "n")), ("named", q().select_count(e)), ("inside", q().where_group(|q| q.where_eq(e, 1)))] {
                if what == "sum" && e == "*" {
                    continue; // (SUM(*) is SQLite's to refuse)
                }
                assert!(q.to_select_sql().is_err(), "{what} {e:?}: {:?}", q.to_select_sql());
            }
        }
        for e in ["users x", "users; --", "users as a b", "a.b"] {
            assert!(q().join(e, "a", "=", "b").to_select_sql().is_err() && QueryBuilder::table(e).to_select_sql().is_err(), "{e}");
        }
        assert!(q().join("users", "a", "= 1 OR 1 =", "b").to_select_sql().is_err() && q().having("id", "OR", 1).to_select_sql().is_err());
        assert!(q().select(&["title, password_hash"]).to_select_sql().is_err() && q().select(&["count(*)"]).to_select_sql().is_err());
    }

    /// What `update` and `delete` can't do they must say: a `limit(1)` that is passed over deletes everything.
    #[test]
    fn a_write_never_passes_over_a_part_of_the_query() {
        let db = shop();
        let t = || QueryBuilder::table("notes");
        for q in [t().limit(1), t().offset(1), t().order_by("id", "asc"), t().join("users", "users.id", "=", "notes.user_id"), t().group_by(&["id"])] {
            assert!(q.delete(&db).is_err() && q.update(&db, &[("title", "x".into())]).is_err());
        }
        assert_eq!((t().count(&db).unwrap(), t().where_eq("title", "tea").delete(&db).unwrap()), (3, 2));
    }

    #[test]
    fn tables_with_types_indexes_and_foreign_keys() {
        let db = shop();
        let bad = |sql: &str| db.exec(sql).unwrap_err();
        assert!(bad("INSERT INTO users (name) VALUES ('12345678901')").contains("CHECK"));
        assert!(bad("INSERT INTO users (name) VALUES ('Ada')").contains("UNIQUE"));
        assert!(bad("INSERT INTO notes (user_id, title, done) VALUES (1, 'x', 2)").contains("CHECK"));
        assert!(bad("INSERT INTO notes (user_id, title) VALUES (9, 'x')").contains("FOREIGN KEY"));
        assert!(bad("INSERT INTO notes (user_id, title) VALUES (1, 'tea')").contains("UNIQUE"));
        assert_eq!(db.scalar_string("SELECT password_hash FROM users", &[]).unwrap().as_deref(), Some("it's secret"));
        let index = db.scalar_int("SELECT COUNT(*) FROM sqlite_master WHERE name IN ('notes_user_id_index', 'notes_user_id_title_unique')", &[]).unwrap();
        assert_eq!(index, 2);
        db.exec("DELETE FROM users WHERE id = 1").unwrap();
        assert_eq!(QueryBuilder::table("notes").count(&db).unwrap(), 1);

        let add = |f: fn(&mut TableBuilder)| Schema::add(&db, "notes", |t| Ok(f(t)));
        for _ in 0..2 {
            add(|t| {
                t.int("stars").default(3);
                t.text("color").nullable();
                t.index(&["stars"]);
            })
            .unwrap();
        }
        assert_eq!(db.scalar_int("SELECT stars FROM notes", &[]).unwrap(), 3);
        assert!(add(|t| { t.text("must"); }).is_err() && add(|t| { t.int("id; --").default(1); }).is_err());
        assert!(Schema::add(&db, "nowhere", |_| Ok(())).is_err());
        let make = |f: fn(&mut TableBuilder)| Schema::create(&db, "other", |t| Ok(f(t)));
        assert!(make(|t| { t.int("a").references("users", "id").on_delete("explode"); }).is_err());
        assert!(make(|t| { t.int("a").references("users", "id").on_delete("set null"); }).is_err());
        assert!(make(|t| { t.int("a").references("users) --", "id"); }).is_err());
        assert!(make(|t| { t.int("a"); t.index(&["a", "b;"]); }).is_err() && !db.list_tables().unwrap().contains(&"other".to_string()));
        let pg = { let mut t = TableBuilder::new(Dialect::Postgres, "x"); t.varchar("a", 9); t.decimal("b", 8, 2); t.json("c"); t.to_create_sql().unwrap() };
        assert_eq!(pg, r#"CREATE TABLE IF NOT EXISTS "x" ("a" VARCHAR(9) NOT NULL, "b" DECIMAL(8, 2) NOT NULL, "c" JSONB NOT NULL)"#);
    }

    /// `or_where` widens what was asked for, not which rows there are.
    #[test]
    fn soft_deleted_rows_stay_away_from_every_query() {
        let db = Connection::open_memory().unwrap();
        db.exec("CREATE TABLE cups (id INTEGER PRIMARY KEY, a INT, b INT, deleted_at INT); INSERT INTO cups VALUES (1, 1, 0, NULL), (2, 0, 2, NULL), (3, 0, 2, 5), (4, 1, 0, 5), (5, 9, 9, NULL)").unwrap();
        let cups = ModelRepo::new("cups").with_soft_deletes();
        let ids = |q: QueryBuilder| q.order_by("id", "asc").get(&db).unwrap().iter().map(|r| r.get("id").unwrap().as_i64().unwrap()).collect::<Vec<_>>();
        assert_eq!(ids(cups.query().where_eq("a", 1).or_where("b", "=", 2)), [1, 2]);
        assert_eq!(ids(cups.query().or_where("b", "=", 2)), [2]);
        assert_eq!(ids(cups.query().or_where("b", "=", 2).or_where_group(|q| q.where_eq("a", 1).or_where("a", "=", 0))), [1, 2]);
        assert_eq!((ids(cups.query()), cups.query().where_eq("a", 1).or_where("b", "=", 2).count(&db).unwrap()), (vec![1, 2, 5], 2));
        assert_eq!(cups.query().where_eq("a", 1).to_select_sql().unwrap().0, r#"SELECT * FROM "cups" WHERE "deleted_at" IS NULL AND "a" = ?"#);
        assert_eq!(cups.query().where_eq("a", 1).or_where("b", "=", 2).update(&db, &[("a", 7.into())]).unwrap(), 2);
        assert_eq!(cups.query().where_eq("a", 7).or_where("b", "=", 2).delete(&db).unwrap(), 2);
        assert_eq!(ids(QueryBuilder::table("cups")), [3, 4, 5], "the deleted ones are as they were");
        assert_eq!(ids(QueryBuilder::table("cups").where_null("deleted_at").or_where("b", "=", 2)), [3, 5], "a query of your own says what it says");
    }

    #[test]
    fn models_have_relations_and_never_show_what_is_hidden() {
        let db = shop();
        let users = ModelRepo::new("users").fillable(&["name"]).hidden(&["password_hash"]).with_soft_deletes().with_timestamps();
        let notes = ModelRepo::new("notes").fillable(&["title", "done"]).hidden(&["price"]).belongs_to("user", &users, "user_id");
        let users = users.has_many("notes", &notes, "user_id");

        let rows = notes.query().order_by("id", "asc").get(&db).unwrap();
        db.clear_query_log();
        let json = notes.with(&db, &rows, &["user"]).unwrap();
        assert_eq!(db.query_log().len(), 1);
        assert_eq!(json[2].get("user").and_then(|u| u.get("name")).and_then(Json::as_str), Some("Bob"));
        let people = users.with(&db, &users.query().order_by("id", "asc").get(&db).unwrap(), &["notes", "notes.user"]).unwrap();
        assert_eq!(people.iter().map(|p| p.get("notes").and_then(Json::as_array).unwrap().len()).collect::<Vec<_>>(), [2, 1, 0]);
        assert!(people[0].get("notes").unwrap().to_json_string().contains(r#""name":"Ada""#));
        for j in json.iter().chain(&people) {
            let t = j.to_json_string();
            assert!(!t.contains("secret") && !t.contains("password") && !t.contains("price"), "{t}");
        }
        assert!(notes.with(&db, &rows, &["password"]).is_err());
        assert!(notes.with(&db, &notes.query().select(&["id"]).get(&db).unwrap(), &["user"]).is_err());

        // Only what differs is written, and only what may be
        db.exec("UPDATE users SET updated_at = 5").unwrap();
        assert_eq!(users.update(&db, 1, &[("name", "Ada".into()), ("password_hash", "x".into())]).unwrap(), Vec::<String>::new());
        assert_eq!(db.scalar_int("SELECT updated_at FROM users WHERE id = 1", &[]).unwrap(), 5);
        assert_eq!(users.update(&db, 1, &[("name", "Ann".into())]).unwrap(), ["name"]);
        assert!(db.scalar_int("SELECT updated_at FROM users WHERE id = 1", &[]).unwrap() > 5);
        assert!(users.update(&db, 1, &[("password_hash", "x".into())]).is_err());
        assert_eq!(users.update(&db, 99, &[("name", "x".into())]).unwrap_err().status, 404);

        users.delete_by_id(&db, 2).unwrap();
        assert_eq!(users.update(&db, 2, &[("name", "x".into())]).unwrap_err().status, 404);
        let json = notes.with(&db, &rows, &["user"]).unwrap();
        assert_eq!(json[2].get("user"), Some(&Json::Null));
        users.restore(&db, 2).unwrap();
        assert!(users.find(&db, 2).unwrap().is_some());
    }

    #[test]
    fn rows_that_go_in_and_come_out() {
        let db = shop();
        let t = || QueryBuilder::table("notes");
        let ids = |q: QueryBuilder| q.order_by("id", "asc").pluck(&db, "id").unwrap().iter().filter_map(SqlValue::as_i64).collect::<Vec<_>>();
        assert_eq!(t().insert(&db, &[("user_id", 3.into()), ("title", "jam".into()), ("done", true.into()), ("price", 4.25.into())]), Ok(4));
        assert_eq!(t().insert(&db, &[]), Err("Cannot insert empty row".into()));
        assert!(t().insert(&db, &[("title) --", "x".into())]).is_err() && t().where_eq("id", 4).update(&db, &[]) == Ok(0));
        // The second time it changes what is there
        let put = |title: &str, price: f64| t().upsert(&db, &[("user_id", 3.into()), ("title", title.into()), ("price", price.into())], &["user_id", "title"], &["price"]);
        assert_eq!((put("jam", 5.5), put("bread", 2.0), t().count(&db)), (Ok(1), Ok(1), Ok(5)));
        assert_eq!(t().where_eq("title", "jam").value(&db, "price"), Ok(Some(5.5.into())));
        assert!(t().upsert(&db, &[("title", "x".into())], &["a b"], &[]).is_err() && t().upsert(&db, &[("title", "x".into())], &["id"], &["x = 1; --"]).is_err());

        let number = |v: Result<SqlValue, String>| v.unwrap().as_f64();
        assert_eq!((number(t().min(&db, "price")), number(t().max(&db, "price")), number(t().where_eq("id", 99).min(&db, "price"))), (Some(1.0), Some(5.5), None));
        assert!(t().group_by(&["user_id"]).max(&db, "price").unwrap_err().contains("select_sum"));
        let per = t().select(&["user_id"]).select_avg("price", "a").select_min("price", "lo").select_max("price", "hi").group_by(&["user_id"]).order_by("user_id", "asc").get(&db).unwrap();
        assert_eq!(["a", "lo", "hi"].map(|k| per[0][k].as_f64()), [Some(1.75), Some(1.0), Some(2.5)]);

        // This, or both of those
        assert_eq!(ids(t().where_eq("title", "milk").or_where_group(|q| q.where_eq("title", "tea").where_eq("user_id", 2))), [2, 3]);
        // One of none is nobody, and none of none is everybody
        assert_eq!((ids(t().where_in("id", vec![])), ids(t().where_not_in("id", vec![])).len(), ids(t().where_in("id", vec![1.into(), 3.into()]))), (vec![], 5, vec![1, 3]));
        assert_eq!((ids(t().limit(0)), ids(t().offset(3)).len(), ids(t().offset(usize::MAX >> 1))), (vec![], 2, vec![]));
        let all: Vec<Json> = t().select(&["id", "title"]).where_eq("id", 1).get_as(&db).unwrap();
        assert_eq!(all[0].to_json_string(), r#"{"id":1,"title":"tea"}"#);
    }

    #[test]
    fn a_table_in_every_database() {
        let make = |d: Dialect| {
            let mut t = TableBuilder::new(d, "x");
            t.id();
            t.text("a").nullable().default(SqlValue::Null);
            t.varchar("b", 9);
            t.int("c").default(-3);
            t.float("d").default(0.5);
            t.boolean("e").default(true);
            t.date("f");
            t.json("g");
            t.blob("h").nullable();
            t.to_create_sql().unwrap()
        };
        assert_eq!(make(Dialect::Postgres), r#"CREATE TABLE IF NOT EXISTS "x" ("id" BIGSERIAL PRIMARY KEY, "a" TEXT DEFAULT NULL, "b" VARCHAR(9) NOT NULL, "c" BIGINT NOT NULL DEFAULT -3, "d" DOUBLE PRECISION NOT NULL DEFAULT 0.5, "e" INTEGER NOT NULL DEFAULT 1 CHECK ("e" IN (0, 1)), "f" TEXT NOT NULL, "g" JSONB NOT NULL, "h" BYTEA)"#);
        assert!(make(Dialect::Mysql).starts_with("CREATE TABLE IF NOT EXISTS `x` (`id` BIGINT AUTO_INCREMENT PRIMARY KEY, `a` TEXT DEFAULT NULL, `b` VARCHAR(9) NOT NULL"));
        assert!(make(Dialect::SqlServer).starts_with("CREATE TABLE IF NOT EXISTS [x] ([id] BIGINT IDENTITY(1,1) PRIMARY KEY, [a] TEXT DEFAULT NULL"));
        let db = Connection::open_memory().unwrap();
        db.exec(&make(Dialect::Sqlite)).unwrap();
        db.exec("INSERT INTO x (b, f, g) VALUES ('123456789', '2026-12-23', '{}')").unwrap();
        assert_eq!(db.query_one("SELECT a, c, d, e, h FROM x", &[]).unwrap().unwrap().into_values().collect::<Vec<_>>(), [SqlValue::Null, (-3).into(), 0.5.into(), 1.into(), SqlValue::Null]);

        // What can't be written is said, and no table is made
        let bad = |f: &dyn Fn(&mut TableBuilder)| Schema::create(&db, "y", |t| Ok(f(t))).unwrap_err();
        for v in [f64::NAN.into(), f64::INFINITY.into(), "x\0y".into(), SqlValue::Blob(vec![1])] {
            assert_eq!(bad(&|t| { t.text("a").default(v.clone()); }), "The default of a can't be written in SQL", "{v:?}");
        }
        assert_eq!(bad(&|t| { t.int("a").on_delete("cascade"); }), "on_delete() on a: say what it refers to with references()");
        assert_eq!(bad(&|t| { t.int("a"); t.index(&[]); }), "An index of y without columns");
        assert_eq!(db.list_tables().unwrap(), ["x"]);

        let lock = |d: Dialect| QueryBuilder::with_dialect(d, "x").where_eq("c", 1).lock_for_update().to_select_sql().unwrap().0;
        assert_eq!([Dialect::Sqlite, Dialect::Postgres, Dialect::Mysql].map(lock), [r#"SELECT * FROM "x" WHERE "c" = ?"#, r#"SELECT * FROM "x" WHERE "c" = ? FOR UPDATE"#, "SELECT * FROM `x` WHERE `c` = ? FOR UPDATE"]);
    }

    #[test]
    fn a_model_makes_and_removes_rows() {
        let db = shop();
        let notes = ModelRepo::new("notes").fillable(&["Title ", "user_id", "id"]);
        assert_eq!(notes.create(&db, &[("title", "jam".into()), ("user_id", 3.into()), ("done", 1.into())]), Ok(4));
        assert_eq!(notes.find(&db, 4).unwrap().unwrap()["done"], SqlValue::Int(0), "only what may be filled in");
        assert!(notes.create(&db, &[("done", 1.into())]).unwrap_err().contains("fillable"));
        assert_eq!((notes.delete_by_id(&db, 4), notes.delete_by_id(&db, 4), notes.find(&db, 4)), (Ok(1), Ok(0), Ok(None)));
        assert_eq!(notes.restore(&db, 4), Err("notes has no soft deletes".into()));
        // (an id over 32 bits is one like the others)
        assert_eq!(notes.create(&db, &[("title", "big".into()), ("user_id", 1.into()), ("id", (1i64 << 40).into())]), Ok(1 << 40));
        assert!(notes.find(&db, 1 << 40).unwrap().is_some() && notes.find(&db, -1).unwrap().is_none());

        let users = QueryBuilder::table("users").select(&["id", "name"]).order_by("id", "asc").get(&db).unwrap();
        let all = ModelRepo::eager_load_has_many(&db, &users, "id", "notes", "user_id").unwrap();
        assert_eq!(all.iter().map(|u| u["notes"].as_array().unwrap().len()).collect::<Vec<_>>(), [3, 1, 0]);
        assert_eq!(ModelRepo::eager_load_has_many(&db, &[], "id", "notes", "user_id"), Ok(vec![]));
    }
}
