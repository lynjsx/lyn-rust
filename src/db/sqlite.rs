//! Native SQLite3 C-ABI Driver (zero external crates; optional `--no-default-features` fallback).
//! Features: WAL mode, foreign keys, busy timeout, prepared statements, nested SAVEPOINT transactions,
//! commit-deferred table write hooks (for `live()` auto-tracking), and SQL profiler query log.

use std::collections::BTreeMap;
use std::sync::{Arc, Condvar, Mutex, MutexGuard};
use std::time::{Duration, Instant};

use crate::json::Json;
use crate::sync::Held;

#[derive(Debug, Clone, PartialEq)]
pub enum SqlValue {
    Null,
    Int(i64),
    Float(f64),
    Text(String),
    Blob(Vec<u8>),
}

impl SqlValue {
    pub fn as_i64(&self) -> Option<i64> {
        match self {
            SqlValue::Int(i) => Some(*i),
            SqlValue::Float(f) => Some(*f as i64),
            SqlValue::Text(s) => s.trim().parse().ok(),
            _ => None,
        }
    }

    pub fn as_f64(&self) -> Option<f64> {
        match self {
            SqlValue::Float(f) => Some(*f),
            SqlValue::Int(i) => Some(*i as f64),
            SqlValue::Text(s) => s.trim().parse().ok(),
            _ => None,
        }
    }

    pub fn as_str(&self) -> Option<&str> {
        match self {
            SqlValue::Text(s) => Some(s.as_str()),
            _ => None,
        }
    }

    pub fn to_json(&self) -> Json {
        match self {
            SqlValue::Null => Json::Null,
            SqlValue::Int(i) => Json::Int(*i),
            SqlValue::Float(f) => Json::Float(*f),
            SqlValue::Text(s) => Json::Str(s.clone()),
            SqlValue::Blob(b) => Json::Str(crate::crypto::base64_encode(b)),
        }
    }

    pub fn from_json(v: &Json) -> Self {
        match v {
            Json::Null => SqlValue::Null,
            Json::Bool(b) => SqlValue::Int(if *b { 1 } else { 0 }),
            Json::Int(i) => SqlValue::Int(*i),
            Json::Float(f) => SqlValue::Float(*f),
            Json::Str(s) => SqlValue::Text(s.clone()),
            Json::Array(_) | Json::Object(_) => SqlValue::Text(v.to_json_string()),
        }
    }
}

impl From<i64> for SqlValue {
    fn from(v: i64) -> Self {
        SqlValue::Int(v)
    }
}
impl From<i32> for SqlValue {
    fn from(v: i32) -> Self {
        SqlValue::Int(v as i64)
    }
}
impl From<f64> for SqlValue {
    fn from(v: f64) -> Self {
        SqlValue::Float(v)
    }
}
impl From<&str> for SqlValue {
    fn from(v: &str) -> Self {
        SqlValue::Text(v.to_string())
    }
}
impl From<String> for SqlValue {
    fn from(v: String) -> Self {
        SqlValue::Text(v)
    }
}
impl From<&String> for SqlValue {
    fn from(s: &String) -> Self {
        SqlValue::Text(s.clone())
    }
}
impl<T: Into<SqlValue>> From<Option<T>> for SqlValue {
    fn from(v: Option<T>) -> Self {
        v.map_or(SqlValue::Null, Into::into)
    }
}
impl From<bool> for SqlValue {
    fn from(v: bool) -> Self {
        SqlValue::Int(if v { 1 } else { 0 })
    }
}

pub type Row = BTreeMap<String, SqlValue>;

pub fn row_to_json(row: &Row) -> Json {
    let mut obj = Json::object();
    for (k, v) in row {
        obj.insert(k.clone(), v.to_json());
    }
    obj
}

#[derive(Debug, Clone)]
pub struct QueryLogEntry {
    pub sql: String,
    /// What was put in for its `?`
    pub bindings: Vec<Json>,
    pub duration_ms: f64,
    pub row_count: usize,
    /// When it was done, in Unix seconds
    pub at: f64,
}

thread_local! {
    /// What the request that this thread answers has asked so far
    static WATCHED: std::cell::RefCell<Option<Vec<QueryLogEntry>>> = const { std::cell::RefCell::new(None) };
}

pub(crate) fn watch_queries() {
    WATCHED.with(|w| *w.borrow_mut() = Some(Vec::new()));
}

pub(crate) fn take_queries() -> Vec<QueryLogEntry> {
    WATCHED.with(|w| w.borrow_mut().take()).unwrap_or_default()
}

type AfterCommit = Box<dyn FnOnce() + Send>;
pub type WriteHook = Arc<dyn Fn(&str) + Send + Sync>;

#[cfg(feature = "sqlite")]
mod ffi {
    use std::ffi::{c_char, c_int, c_void};

    pub enum Sqlite3 {}
    pub enum Sqlite3Stmt {}

    pub const SQLITE_OK: c_int = 0;
    pub const SQLITE_ROW: c_int = 100;
    pub const SQLITE_DONE: c_int = 101;

    pub const SQLITE_INTEGER: c_int = 1;
    pub const SQLITE_FLOAT: c_int = 2;
    pub const SQLITE_TEXT: c_int = 3;
    pub const SQLITE_BLOB: c_int = 4;
    pub const SQLITE_NULL: c_int = 5;

    pub const SQLITE_OPEN_READWRITE: c_int = 0x0000_0002;
    pub const SQLITE_OPEN_CREATE: c_int = 0x0000_0004;
    pub const SQLITE_OPEN_FULLMUTEX: c_int = 0x0001_0000;

    unsafe extern "C" {
        pub fn sqlite3_open_v2(
            filename: *const c_char,
            pp_db: *mut *mut Sqlite3,
            flags: c_int,
            z_vfs: *const c_char,
        ) -> c_int;
        pub fn sqlite3_close(db: *mut Sqlite3) -> c_int;
        pub fn sqlite3_errmsg(db: *mut Sqlite3) -> *const c_char;
        pub fn sqlite3_exec(
            db: *mut Sqlite3,
            sql: *const c_char,
            callback: Option<extern "C" fn(*mut c_void, c_int, *mut *mut c_char, *mut *mut c_char) -> c_int>,
            arg: *mut c_void,
            errmsg: *mut *mut c_char,
        ) -> c_int;
        pub fn sqlite3_free(ptr: *mut c_void);
        pub fn sqlite3_prepare_v2(
            db: *mut Sqlite3,
            z_sql: *const c_char,
            n_byte: c_int,
            pp_stmt: *mut *mut Sqlite3Stmt,
            pz_tail: *mut *const c_char,
        ) -> c_int;
        pub fn sqlite3_step(stmt: *mut Sqlite3Stmt) -> c_int;
        pub fn sqlite3_finalize(stmt: *mut Sqlite3Stmt) -> c_int;
        pub fn sqlite3_bind_null(stmt: *mut Sqlite3Stmt, idx: c_int) -> c_int;
        pub fn sqlite3_bind_int64(stmt: *mut Sqlite3Stmt, idx: c_int, val: i64) -> c_int;
        pub fn sqlite3_bind_double(stmt: *mut Sqlite3Stmt, idx: c_int, val: f64) -> c_int;
        pub fn sqlite3_bind_text(
            stmt: *mut Sqlite3Stmt,
            idx: c_int,
            val: *const c_char,
            n_bytes: c_int,
            destructor: isize,
        ) -> c_int;
        pub fn sqlite3_bind_blob(
            stmt: *mut Sqlite3Stmt,
            idx: c_int,
            val: *const c_void,
            n_bytes: c_int,
            destructor: isize,
        ) -> c_int;
        pub fn sqlite3_column_count(stmt: *mut Sqlite3Stmt) -> c_int;
        pub fn sqlite3_column_name(stmt: *mut Sqlite3Stmt, idx: c_int) -> *const c_char;
        pub fn sqlite3_column_type(stmt: *mut Sqlite3Stmt, idx: c_int) -> c_int;
        pub fn sqlite3_column_int64(stmt: *mut Sqlite3Stmt, idx: c_int) -> i64;
        pub fn sqlite3_column_double(stmt: *mut Sqlite3Stmt, idx: c_int) -> f64;
        pub fn sqlite3_column_text(stmt: *mut Sqlite3Stmt, idx: c_int) -> *const u8;
        pub fn sqlite3_column_blob(stmt: *mut Sqlite3Stmt, idx: c_int) -> *const c_void;
        pub fn sqlite3_column_bytes(stmt: *mut Sqlite3Stmt, idx: c_int) -> c_int;
        pub fn sqlite3_changes(db: *mut Sqlite3) -> c_int;
        pub fn sqlite3_total_changes(db: *mut Sqlite3) -> c_int;
        pub fn sqlite3_get_autocommit(db: *mut Sqlite3) -> c_int;
        pub fn sqlite3_last_insert_rowid(db: *mut Sqlite3) -> i64;
    }

    unsafe extern "C" {
        pub fn sqlite3_stmt_readonly(stmt: *mut Sqlite3Stmt) -> c_int;
    }

    pub const SQLITE_TRANSIENT: isize = -1;
}

struct InnerDb {
    #[cfg(feature = "sqlite")]
    raw: *mut ffi::Sqlite3,
    tx_depth: usize,
    /// The thread whose transaction is open: nobody else's statements may run until it ends
    tx_owner: Option<std::thread::ThreadId>,
    pending_write_tables: Vec<String>,
    /// What waits for the commit: how deep the transaction was that it came from, and what to do
    after_commit: Vec<(usize, AfterCommit)>,
    write_hooks: Vec<WriteHook>,
    query_log: Vec<QueryLogEntry>,
}

// SAFETY: InnerDb is always accessed exclusively behind a Mutex.
unsafe impl Send for InnerDb {}

impl Drop for InnerDb {
    fn drop(&mut self) {
        #[cfg(feature = "sqlite")]
        if !self.raw.is_null() {
            unsafe {
                ffi::sqlite3_close(self.raw);
            }
            self.raw = std::ptr::null_mut();
        }
    }
}

#[derive(Clone)]
pub struct Connection {
    inner: Arc<Mutex<InnerDb>>,
    /// Signaled when a transaction ends
    free: Arc<Condvar>,
    pub path: String,
}

/// How long a statement waits for another thread's transaction.
const BUSY_TIMEOUT: Duration = Duration::from_secs(5);

/// A transaction that is rolled back unless it is committed.
struct OpenTransaction<'a> {
    db: &'a Connection,
    depth: usize,
    done: bool,
}

impl Drop for OpenTransaction<'_> {
    fn drop(&mut self) {
        if self.done {
            return;
        }
        let d = self.depth;
        let sql = if d == 0 { "ROLLBACK".to_string() } else { format!("ROLLBACK TO SAVEPOINT lyn_sp_{0}; RELEASE SAVEPOINT lyn_sp_{0}", d) };
        let _ = self.db.exec(&sql);
        self.db.end_transaction(d, false);
    }
}

impl Connection {
    pub fn open_memory() -> Result<Self, String> {
        Self::open_sqlite(":memory:", false)
    }

    #[cfg(feature = "sqlite")]
    pub fn open_sqlite(path: &str, wal: bool) -> Result<Self, String> {
        use std::ffi::CString;
        if path.contains('\0') {
            return Err("Database path contains NUL byte".to_string());
        }
        let cpath = CString::new(path).map_err(|_| "Invalid DB path")?;
        let mut raw: *mut ffi::Sqlite3 = std::ptr::null_mut();
        let flags = ffi::SQLITE_OPEN_READWRITE | ffi::SQLITE_OPEN_CREATE | ffi::SQLITE_OPEN_FULLMUTEX;
        let rc = unsafe { ffi::sqlite3_open_v2(cpath.as_ptr(), &mut raw, flags, std::ptr::null()) };
        if rc != ffi::SQLITE_OK || raw.is_null() {
            let msg = if !raw.is_null() {
                let s = unsafe { std::ffi::CStr::from_ptr(ffi::sqlite3_errmsg(raw)) }
                    .to_string_lossy()
                    .into_owned();
                unsafe { ffi::sqlite3_close(raw) };
                s
            } else {
                format!("sqlite3_open_v2 failed ({})", rc)
            };
            return Err(msg);
        }

        let conn = Self {
            inner: Arc::new(Mutex::new(InnerDb {
                raw,
                tx_depth: 0,
                tx_owner: None,
                pending_write_tables: Vec::new(),
                after_commit: Vec::new(),
                write_hooks: Vec::new(),
                query_log: Vec::new(),
            })),
            free: Arc::new(Condvar::new()),
            path: path.to_string(),
        };

        conn.exec("PRAGMA foreign_keys = ON; PRAGMA busy_timeout = 5000;")?;
        if wal && path != ":memory:" {
            let _ = conn.exec("PRAGMA journal_mode = WAL; PRAGMA synchronous = NORMAL;");
        }
        Ok(conn)
    }

    #[cfg(not(feature = "sqlite"))]
    pub fn open_sqlite(path: &str, _wal: bool) -> Result<Self, String> {
        Err(format!("SQLite feature is disabled; cannot open '{}'", path))
    }

    /// The database, for this thread. One connection has one transaction at a time, so while another thread's is open this
    /// waits for its end: a statement that ran in it would be rolled back with it.
    fn lock(&self) -> Result<MutexGuard<'_, InnerDb>, String> {
        let me = std::thread::current().id();
        let until = Instant::now() + BUSY_TIMEOUT;
        let mut g = self.inner.lock().held();
        while g.tx_owner.is_some_and(|o| o != me) {
            let left = until.saturating_duration_since(Instant::now());
            if left.is_zero() {
                return Err("The database is busy: another transaction is still open".to_string());
            }
            g = self.free.wait_timeout(g, left).unwrap_or_else(|e| e.into_inner()).0;
        }
        Ok(g)
    }

    /// Another connection to the same file, for a long question: the app's own can answer nobody else meanwhile. None when
    /// only the app's sees what it sees: a database in memory, or one with others attached.
    pub(crate) fn aside(&self) -> Option<Self> {
        let file = std::path::Path::new(&self.path).is_file() && self.query("PRAGMA database_list", &[]).is_ok_and(|l| l.iter().all(|r| matches!(r.get("name").and_then(SqlValue::as_str), Some("main" | "temp"))));
        file.then(|| Self::open_sqlite(&self.path, false).ok()).flatten()
    }

    /// Whether a transaction is open that `transaction` didn't begin: somebody ran a `BEGIN`.
    pub(crate) fn is_left_open(&self) -> bool {
        #[cfg(feature = "sqlite")]
        return self.lock().is_ok_and(|g| g.tx_depth == 0 && unsafe { ffi::sqlite3_get_autocommit(g.raw) } == 0);
        #[cfg(not(feature = "sqlite"))]
        false
    }

    pub fn add_write_hook(&self, hook: WriteHook) {
        self.inner.lock().held().write_hooks.push(hook);
    }

    pub fn query_log(&self) -> Vec<QueryLogEntry> {
        self.inner.lock().held().query_log.clone()
    }

    pub fn clear_query_log(&self) {
        self.inner.lock().held().query_log.clear();
    }

    /// Executes one or more SQL statements without parameters (DDL / migrations / scripts).
    #[cfg(feature = "sqlite")]
    pub fn exec(&self, sql: &str) -> Result<(), String> {
        use std::ffi::CString;
        if sql.contains('\0') {
            return Err("SQL contains forbidden NUL byte (H-22)".to_string());
        }
        let csql = CString::new(sql).map_err(|_| "Invalid SQL string")?;
        let start = Instant::now();
        let mut guard = self.lock()?;
        let mut errmsg: *mut std::ffi::c_char = std::ptr::null_mut();
        let rc = unsafe { ffi::sqlite3_exec(guard.raw, csql.as_ptr(), None, std::ptr::null_mut(), &mut errmsg) };
        let elapsed = start.elapsed().as_secs_f64() * 1000.0;
        record_log(&mut guard, sql, &[], elapsed, 0);
        if rc != ffi::SQLITE_OK {
            let msg = if !errmsg.is_null() {
                let s = unsafe { std::ffi::CStr::from_ptr(errmsg) }.to_string_lossy().into_owned();
                unsafe { ffi::sqlite3_free(errmsg as *mut std::ffi::c_void) };
                s
            } else {
                format!("sqlite3_exec failed ({})", rc)
            };
            return Err(msg);
        }
        let told = written(&mut guard, sql);
        drop(guard); // (what is told may ask the database itself)
        tell(told);
        Ok(())
    }

    #[cfg(not(feature = "sqlite"))]
    pub fn exec(&self, _sql: &str) -> Result<(), String> {
        Err("SQLite feature disabled".to_string())
    }

    /// Runs a parameterized query returning rows (`Vec<Row>`). Rejects NUL bytes in SQL (H-22).
    #[cfg(feature = "sqlite")]
    pub fn query(&self, sql: &str, params: &[SqlValue]) -> Result<Vec<Row>, String> {
        if sql.contains('\0') {
            return Err("SQL contains forbidden NUL byte (H-22)".to_string());
        }
        let start = Instant::now();
        let mut guard = self.lock()?;
        let rows = query_locked(guard.raw, sql, params)?;
        let elapsed = start.elapsed().as_secs_f64() * 1000.0;
        record_log(&mut guard, sql, params, elapsed, rows.len());
        Ok(rows)
    }

    #[cfg(not(feature = "sqlite"))]
    pub fn query(&self, _sql: &str, _params: &[SqlValue]) -> Result<Vec<Row>, String> {
        Err("SQLite feature disabled".to_string())
    }

    /// The rows for a person to look at, as JSON objects with the columns in the order of the statement: the first `keep` of
    /// them, and how many rows there are. Bytes that are no text say so. With `read_only` the statement can't change the
    /// database, whatever it says.
    #[cfg(feature = "sqlite")]
    pub fn query_json(&self, sql: &str, params: &[SqlValue], keep: usize, read_only: bool) -> Result<(Vec<Json>, usize), String> {
        /// (also after a panic, the app can write again)
        struct QueryOnly(*mut ffi::Sqlite3);
        impl QueryOnly {
            fn set(raw: *mut ffi::Sqlite3, sql: &std::ffi::CStr) -> bool {
                unsafe { ffi::sqlite3_exec(raw, sql.as_ptr(), None, std::ptr::null_mut(), std::ptr::null_mut()) == ffi::SQLITE_OK }
            }
        }
        impl Drop for QueryOnly {
            fn drop(&mut self) {
                Self::set(self.0, c"PRAGMA query_only = OFF");
            }
        }
        if sql.contains('\0') {
            return Err("SQL contains forbidden NUL byte (H-22)".to_string());
        }
        let start = Instant::now();
        let mut guard = self.lock()?;
        let (mut rows, mut count) = (Vec::new(), 0usize);
        {
            let _off = read_only.then(|| QueryOnly(guard.raw));
            if read_only && !QueryOnly::set(guard.raw, c"PRAGMA query_only = ON") {
                return Err("The database can't be made read-only".to_string());
            }
            run_locked(guard.raw, sql, params, read_only, &mut |names, values| {
                count += 1;
                if rows.len() < keep {
                    rows.push(Json::from_pairs(names.iter().map(String::as_str).zip(values.iter().map(shown))));
                }
            })?
            .ok_or(NO_STATEMENT)?;
        }
        let elapsed = start.elapsed().as_secs_f64() * 1000.0;
        record_log(&mut guard, sql, params, elapsed, count);
        Ok((rows, count))
    }

    /// Runs the statements that a person wrote, one after another, and gives how many rows they changed. A transaction that
    /// they leave open is rolled back, which is an error: everything the app writes later would be in it.
    #[cfg(feature = "sqlite")]
    pub(crate) fn run_script(&self, sql: &str) -> Result<usize, String> {
        if sql.contains('\0') {
            return Err("SQL contains forbidden NUL byte (H-22)".to_string());
        }
        let start = Instant::now();
        let mut guard = self.lock()?;
        let raw = guard.raw;
        let in_transaction = || unsafe { ffi::sqlite3_get_autocommit(raw) } == 0;
        let was_open = in_transaction();
        let (mut at, mut done, mut changed, mut told) = (0, 0, 0, Vec::new());
        let mut result = loop {
            let before = unsafe { ffi::sqlite3_total_changes(raw) };
            match run_locked(raw, &sql[at..], &[], false, &mut |_, _| {}) {
                Ok(Some(end)) => {
                    // (`changes` is still that of an earlier statement after one that changes no rows)
                    if unsafe { ffi::sqlite3_total_changes(raw) } != before {
                        changed += unsafe { ffi::sqlite3_changes(raw) } as usize;
                    }
                    told.extend(written(&mut guard, sql[at..at + end].trim_start()));
                    (at, done) = (at + end, done + 1);
                }
                Ok(None) if done == 0 => break Err(NO_STATEMENT.to_string()),
                Ok(None) => break Ok(changed),
                Err(e) if done == 0 => break Err(e),
                Err(e) => break Err(format!("Statement {}: {}", done + 1, e)),
            }
        };
        if in_transaction() && !was_open {
            // (when it fails too, what went wrong before is still what to say)
            let _ = query_locked(raw, "ROLLBACK", &[]);
            told.clear();
            result = Err(match result {
                Ok(_) => "The transaction was still open at the end, so it was rolled back: write its COMMIT too".to_string(),
                Err(e) => format!("{e} (its transaction was rolled back)"),
            });
        }
        let elapsed = start.elapsed().as_secs_f64() * 1000.0;
        record_log(&mut guard, sql, &[], elapsed, changed);
        drop(guard);
        told.into_iter().for_each(|t| tell(Some(t)));
        result
    }

    #[cfg(not(feature = "sqlite"))]
    pub(crate) fn run_script(&self, _sql: &str) -> Result<usize, String> {
        Err("SQLite feature disabled".to_string())
    }

    #[cfg(not(feature = "sqlite"))]
    pub fn query_json(&self, _sql: &str, _params: &[SqlValue], _keep: usize, _read_only: bool) -> Result<(Vec<Json>, usize), String> {
        Err("SQLite feature disabled".to_string())
    }

    pub fn query_one(&self, sql: &str, params: &[SqlValue]) -> Result<Option<Row>, String> {
        Ok(self.query(sql, params)?.into_iter().next())
    }

    /// The rows as values of a type: a struct of a `.lynrs` file gets the columns named as its fields.
    /// `db.select::<Task>("SELECT id, title FROM tasks WHERE done = ?", &[false.into()])?`
    pub fn select<T: crate::native::rt::FromJson>(&self, sql: &str, params: &[SqlValue]) -> Result<Vec<T>, String> {
        self.query(sql, params)?.iter().map(|r| T::from_json(&row_to_json(r))).collect()
    }

    /// The first of the rows `select` gives.
    pub fn select_one<T: crate::native::rt::FromJson>(&self, sql: &str, params: &[SqlValue]) -> Result<Option<T>, String> {
        Ok(self.select(sql, params)?.into_iter().next())
    }

    /// Runs a parameterized INSERT/UPDATE/DELETE returning `(changes, last_insert_rowid)`.
    #[cfg(feature = "sqlite")]
    pub fn execute(&self, sql: &str, params: &[SqlValue]) -> Result<(usize, i64), String> {
        if sql.contains('\0') {
            return Err("SQL contains forbidden NUL byte (H-22)".to_string());
        }
        let start = Instant::now();
        let mut guard = self.lock()?;
        let _ = query_locked(guard.raw, sql, params)?;
        let changes = unsafe { ffi::sqlite3_changes(guard.raw) } as usize;
        let last_id = unsafe { ffi::sqlite3_last_insert_rowid(guard.raw) };
        let elapsed = start.elapsed().as_secs_f64() * 1000.0;
        record_log(&mut guard, sql, params, elapsed, changes);
        let told = written(&mut guard, sql);
        drop(guard);
        tell(told);
        Ok((changes, last_id))
    }

    #[cfg(not(feature = "sqlite"))]
    pub fn execute(&self, _sql: &str, _params: &[SqlValue]) -> Result<(usize, i64), String> {
        Err("SQLite feature disabled".to_string())
    }

    pub fn scalar_int(&self, sql: &str, params: &[SqlValue]) -> Result<i64, String> {
        let rows = self.query(sql, params)?;
        if let Some(first) = rows.first() {
            if let Some(val) = first.values().next() {
                return match val {
                    SqlValue::Int(i) => Ok(*i),
                    SqlValue::Float(f) => Ok(*f as i64),
                    SqlValue::Text(s) => Ok(s.parse().unwrap_or(0)),
                    _ => Ok(0),
                };
            }
        }
        Ok(0)
    }

    pub fn scalar_string(&self, sql: &str, params: &[SqlValue]) -> Result<Option<String>, String> {
        let rows = self.query(sql, params)?;
        if let Some(first) = rows.first() {
            if let Some(val) = first.values().next() {
                return match val {
                    SqlValue::Null => Ok(None),
                    SqlValue::Text(s) => Ok(Some(s.clone())),
                    SqlValue::Int(i) => Ok(Some(i.to_string())),
                    SqlValue::Float(f) => Ok(Some(f.to_string())),
                    SqlValue::Blob(_) => Ok(None),
                };
            }
        }
        Ok(None)
    }

    /// Race-safe transaction with `BEGIN IMMEDIATE` option and nested `SAVEPOINT` support (H-22).
    /// DB write hooks fire ONLY after the outermost `COMMIT` and are dropped on `ROLLBACK`!
    pub fn transaction<T, F>(&self, immediate: bool, f: F) -> Result<T, String>
    where
        F: FnOnce(&Connection) -> Result<T, String>,
    {
        let depth = {
            let mut g = self.lock()?;
            let d = g.tx_depth;
            g.tx_depth += 1;
            g.tx_owner = Some(std::thread::current().id());
            d
        };
        // (also when `f` panics: the transaction must not stay open for whoever comes next)
        let mut open = OpenTransaction { db: self, depth, done: false };

        let begin_sql = if depth == 0 {
            if immediate { "BEGIN IMMEDIATE" } else { "BEGIN" }.to_string()
        } else {
            format!("SAVEPOINT lyn_sp_{}", depth)
        };
        if let Err(e) = self.exec(&begin_sql) {
            open.done = true;
            self.end_transaction(depth, false);
            return Err(e);
        }

        let val = f(self)?; // (an error rolls back)
        let commit_sql = if depth == 0 {
            "COMMIT".to_string()
        } else {
            format!("RELEASE SAVEPOINT lyn_sp_{}", depth)
        };
        self.exec(&commit_sql)?;
        open.done = true;
        let (hooks, tables, after) = self.end_transaction(depth, true);
        for t in &tables {
            for h in &hooks {
                h(t);
            }
        }
        for f in after {
            run_after(f);
        }
        Ok(val)
    }

    /// Does something once what was written is there for everyone: after the commit of the outermost transaction that this
    /// thread has open, or at once without one. It never happens when that transaction is rolled back, or the one inside it
    /// that asked. A panic in it is logged, as the data is saved already.
    pub fn after_commit(&self, f: impl FnOnce() + Send + 'static) -> Result<(), String> {
        let mut g = self.lock()?;
        if g.tx_depth > 0 {
            let depth = g.tx_depth;
            g.after_commit.push((depth, Box::new(f)));
            return Ok(());
        }
        drop(g);
        run_after(Box::new(f));
        Ok(())
    }

    /// Leaves a transaction; after the outermost, other threads may go on. What to do when it was committed: the write hooks
    /// with their tables, and what waited for it.
    fn end_transaction(&self, depth: usize, committed: bool) -> (Vec<WriteHook>, Vec<String>, Vec<AfterCommit>) {
        let mut g = self.inner.lock().held();
        g.tx_depth = depth;
        if committed {
            // (from here on it goes with the transaction around it)
            g.after_commit.iter_mut().for_each(|a| a.0 = a.0.min(depth));
        } else {
            g.after_commit.retain(|a| a.0 <= depth);
        }
        if depth > 0 {
            return Default::default();
        }
        let tables = std::mem::take(&mut g.pending_write_tables);
        let hooks = if committed && !tables.is_empty() { g.write_hooks.clone() } else { Vec::new() };
        let after = std::mem::take(&mut g.after_commit).into_iter().map(|a| a.1).collect();
        g.tx_owner = None;
        drop(g);
        self.free.notify_all();
        (hooks, tables, after)
    }

    /// The columns of a table: `name`, `type`, `nullable`, `default`, `pk`. None when there is no such table.
    pub fn columns(&self, table: &str) -> Result<Vec<Json>, String> {
        let quoted = format!("\"{}\"", table.replace('"', "\"\""));
        let rows = self.query(&format!("PRAGMA table_info({})", quoted), &[])?;
        Ok(rows
            .iter()
            .map(|r| {
                let int = |k: &str| r.get(k).and_then(SqlValue::as_i64).unwrap_or(0);
                let json = |k: &str| r.get(k).map_or(Json::Null, SqlValue::to_json);
                Json::from_pairs([
                    ("name", json("name")),
                    ("type", json("type")),
                    ("nullable", Json::Bool(int("notnull") == 0)),
                    ("default", json("dflt_value")),
                    ("pk", Json::Bool(int("pk") > 0)),
                ])
            })
            .collect())
    }

    pub fn list_tables(&self) -> Result<Vec<String>, String> {
        let rows = self.query(
            "SELECT name FROM sqlite_master WHERE type = 'table' AND name NOT GLOB 'sqlite_*' ORDER BY name",
            &[],
        )?;
        Ok(rows
            .into_iter()
            .filter_map(|r| match r.get("name") {
                Some(SqlValue::Text(s)) => Some(s.clone()),
                _ => None,
            })
            .collect())
    }
}

fn run_after(f: AfterCommit) {
    if std::panic::catch_unwind(std::panic::AssertUnwindSafe(f)).is_err() {
        eprintln!("[lyn] after_commit: what waited for a commit panicked");
    }
}

#[cfg(feature = "sqlite")]
fn record_log(guard: &mut InnerDb, sql: &str, params: &[SqlValue], duration_ms: f64, row_count: usize) {
    if guard.query_log.len() >= 200 {
        guard.query_log.remove(0);
    }
    // (a file in a column is no reason to keep it twice)
    let shown = |v: &SqlValue| match v {
        SqlValue::Text(t) if t.len() > 1024 => Json::from(format!("{}…", t.chars().take(1000).collect::<String>())),
        SqlValue::Blob(b) => Json::from(format!("({} bytes)", b.len())),
        v => v.to_json(),
    };
    // (of a longer one Studio shows the start, and only that one: 100,000 characters)
    let mut end = sql.len().min(400_001);
    while !sql.is_char_boundary(end) {
        end -= 1;
    }
    let entry = QueryLogEntry { sql: sql[..end].to_string(), bindings: params.iter().map(shown).collect(), duration_ms, row_count, at: std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).map_or(0.0, |d| d.as_secs_f64()) };
    WATCHED.with(|w| {
        if let Some(list) = w.borrow_mut().as_mut() {
            // (the others are only counted)
            let shown = list.len() < crate::dev::profiler::MAX_QUERIES;
            list.push(if shown { entry.clone() } else { QueryLogEntry { sql: String::new(), bindings: Vec::new(), ..entry.clone() } });
        }
    });
    guard.query_log.push(entry);
}

/// The hooks to run now for a statement that wrote to a table. In a transaction they wait for its end.
#[cfg(feature = "sqlite")]
fn written(guard: &mut InnerDb, sql: &str) -> Option<(Vec<WriteHook>, String)> {
    let table = extract_mutated_table(sql)?;
    if guard.tx_depth == 0 {
        return Some((guard.write_hooks.clone(), table));
    }
    if !guard.pending_write_tables.contains(&table) {
        guard.pending_write_tables.push(table);
    }
    None
}

#[cfg(feature = "sqlite")]
fn tell(told: Option<(Vec<WriteHook>, String)>) {
    if let Some((hooks, table)) = told {
        hooks.iter().for_each(|h| h(&table));
    }
}

#[cfg(feature = "sqlite")]
fn extract_mutated_table(sql: &str) -> Option<String> {
    let tokens: Vec<&str> = sql.split_whitespace().collect();
    if tokens.len() < 2 {
        return None;
    }
    let first = tokens[0].to_ascii_uppercase();
    let candidate = match first.as_str() {
        "INSERT" => {
            let idx = tokens.iter().position(|t| t.eq_ignore_ascii_case("INTO"))?;
            tokens.get(idx + 1)?
        }
        "UPDATE" => {
            if tokens.get(1)?.eq_ignore_ascii_case("OR") {
                tokens.get(3)?
            } else {
                tokens.get(1)?
            }
        }
        "DELETE" => {
            let idx = tokens.iter().position(|t| t.eq_ignore_ascii_case("FROM"))?;
            tokens.get(idx + 1)?
        }
        _ => return None,
    };
    let clean = candidate
        .trim_matches(|c| matches!(c, '"' | '`' | '[' | ']' | '('))
        .split('(')
        .next()
        .unwrap_or("");
    if clean.is_empty() {
        None
    } else {
        Some(clean.to_string())
    }
}

#[cfg(feature = "sqlite")]
fn query_locked(raw: *mut ffi::Sqlite3, sql: &str, params: &[SqlValue]) -> Result<Vec<Row>, String> {
    let mut rows = Vec::new();
    run_locked(raw, sql, params, false, &mut |names, values| rows.push(names.iter().cloned().zip(values).collect::<Row>()))?.ok_or(NO_STATEMENT)?;
    Ok(rows)
}

#[cfg(feature = "sqlite")]
const NO_STATEMENT: &str = "There is no SQL statement in it";

/// A value for a person to look at.
#[cfg(feature = "sqlite")]
fn shown(v: &SqlValue) -> Json {
    let SqlValue::Blob(b) = v else { return v.to_json() };
    if let Ok(text) = std::str::from_utf8(b) {
        return Json::from(text);
    }
    let hex: String = b.iter().take(32).map(|b| format!("{b:02x}")).collect();
    let size = b.len().to_string();
    let grouped: String = size.chars().enumerate().flat_map(|(i, c)| (i > 0 && (size.len() - i) % 3 == 0).then_some(',').into_iter().chain([c])).collect();
    Json::from(format!("binary, {} bytes: 0x{}{}", grouped, hex, if b.len() > 32 { "..." } else { "" }))
}

/// How long a text is, for SQLite. A length that doesn't fit would be negative, which means "up to the next zero byte".
#[cfg(feature = "sqlite")]
fn length(bytes: usize) -> Result<std::ffi::c_int, String> {
    bytes.try_into().map_err(|_| "This is longer than SQLite takes (2 GB)".to_string())
}

/// Runs the first statement of `sql`, and gives each row with the names of its columns, in the order of the statement.
/// `read_only`: refuses one that SQLite says can change the database. Gives where the statement ends, or `None` when there
/// is only space and comments.
#[cfg(feature = "sqlite")]
fn run_locked(raw: *mut ffi::Sqlite3, sql: &str, params: &[SqlValue], read_only: bool, each: &mut dyn FnMut(&[String], Vec<SqlValue>)) -> Result<Option<usize>, String> {
    use std::ffi::{c_char, c_int, c_void, CStr};

    let mut stmt: *mut ffi::Sqlite3Stmt = std::ptr::null_mut();
    let mut tail: *const c_char = std::ptr::null();
    let rc = unsafe {
        ffi::sqlite3_prepare_v2(
            raw,
            sql.as_ptr() as *const c_char,
            length(sql.len())?,
            &mut stmt,
            &mut tail,
        )
    };
    if rc == ffi::SQLITE_OK && stmt.is_null() {
        return Ok(None);
    }
    if rc != ffi::SQLITE_OK {
        let msg = unsafe { CStr::from_ptr(ffi::sqlite3_errmsg(raw)) }
            .to_string_lossy()
            .into_owned();
        return Err(msg);
    }

    struct StmtGuard(*mut ffi::Sqlite3Stmt);
    impl Drop for StmtGuard {
        fn drop(&mut self) {
            unsafe {
                ffi::sqlite3_finalize(self.0);
            }
        }
    }
    let _guard = StmtGuard(stmt);
    if read_only && unsafe { ffi::sqlite3_stmt_readonly(stmt) } == 0 {
        return Err("This statement can change the database".to_string());
    }

    for (idx, val) in params.iter().enumerate() {
        let p = (idx + 1) as c_int;
        let brc = unsafe {
            match val {
                SqlValue::Null => ffi::sqlite3_bind_null(stmt, p),
                SqlValue::Int(i) => ffi::sqlite3_bind_int64(stmt, p, *i),
                SqlValue::Float(f) => ffi::sqlite3_bind_double(stmt, p, *f),
                SqlValue::Text(s) => ffi::sqlite3_bind_text(
                    stmt,
                    p,
                    s.as_ptr() as *const c_char,
                    length(s.len())?,
                    ffi::SQLITE_TRANSIENT,
                ),
                SqlValue::Blob(b) => ffi::sqlite3_bind_blob(
                    stmt,
                    p,
                    b.as_ptr() as *const c_void,
                    length(b.len())?,
                    ffi::SQLITE_TRANSIENT,
                ),
            }
        };
        if brc != ffi::SQLITE_OK {
            let msg = unsafe { CStr::from_ptr(ffi::sqlite3_errmsg(raw)) }
                .to_string_lossy()
                .into_owned();
            return Err(msg);
        }
    }

    let col_count = unsafe { ffi::sqlite3_column_count(stmt) };
    let names: Vec<String> = (0..col_count)
        .map(|c| {
            let name = unsafe { ffi::sqlite3_column_name(stmt, c) };
            if name.is_null() { format!("col_{}", c) } else { unsafe { CStr::from_ptr(name) }.to_string_lossy().into_owned() }
        })
        .collect();
    loop {
        let step_rc = unsafe { ffi::sqlite3_step(stmt) };
        if step_rc == ffi::SQLITE_DONE {
            break;
        }
        if step_rc != ffi::SQLITE_ROW {
            let msg = unsafe { CStr::from_ptr(ffi::sqlite3_errmsg(raw)) }
                .to_string_lossy()
                .into_owned();
            return Err(msg);
        }
        let mut row = Vec::with_capacity(names.len());
        for c in 0..col_count {
            let ctype = unsafe { ffi::sqlite3_column_type(stmt, c) };
            let val = match ctype {
                ffi::SQLITE_NULL => SqlValue::Null,
                ffi::SQLITE_INTEGER => SqlValue::Int(unsafe { ffi::sqlite3_column_int64(stmt, c) }),
                ffi::SQLITE_FLOAT => SqlValue::Float(unsafe { ffi::sqlite3_column_double(stmt, c) }),
                ffi::SQLITE_TEXT => {
                    let ptr = unsafe { ffi::sqlite3_column_text(stmt, c) };
                    let len = unsafe { ffi::sqlite3_column_bytes(stmt, c) } as usize;
                    if ptr.is_null() {
                        SqlValue::Text(String::new())
                    } else {
                        let slice = unsafe { std::slice::from_raw_parts(ptr, len) };
                        SqlValue::Text(String::from_utf8_lossy(slice).into_owned())
                    }
                }
                ffi::SQLITE_BLOB => {
                    let ptr = unsafe { ffi::sqlite3_column_blob(stmt, c) } as *const u8;
                    let len = unsafe { ffi::sqlite3_column_bytes(stmt, c) } as usize;
                    if ptr.is_null() {
                        SqlValue::Blob(Vec::new())
                    } else {
                        let slice = unsafe { std::slice::from_raw_parts(ptr, len) };
                        SqlValue::Blob(slice.to_vec())
                    }
                }
                _ => SqlValue::Null,
            };
            row.push(val);
        }
        each(&names, row);
    }

    Ok(Some(tail as usize - sql.as_ptr() as usize))
}

#[cfg(all(test, feature = "sqlite"))]
mod tests {
    use super::*;

    /// Requests share a connection: one's writes must not become part of another's open transaction.
    #[test]
    fn a_write_waits_for_another_threads_transaction() {
        let db = Connection::open_memory().unwrap();
        db.exec("CREATE TABLE t (who TEXT)").unwrap();
        let (tell, started) = std::sync::mpsc::channel();
        let other = db.clone();
        let first = std::thread::spawn(move || {
            let r: Result<(), String> = other.transaction(true, |c| {
                c.execute("INSERT INTO t VALUES ('first')", &[])?;
                tell.send(()).unwrap();
                std::thread::sleep(std::time::Duration::from_millis(150));
                c.execute("INSERT INTO t VALUES ('first again')", &[])?;
                Err("rolled back".into())
            });
            assert!(r.is_err());
        });
        started.recv().unwrap();
        db.execute("INSERT INTO t VALUES ('second')", &[]).unwrap();
        db.transaction(true, |c| c.execute("INSERT INTO t VALUES ('third')", &[])).unwrap();
        first.join().unwrap();
        let rows = db.query("SELECT who FROM t ORDER BY rowid", &[]).unwrap();
        let who: Vec<_> = rows.iter().map(|r| r.get("who").and_then(SqlValue::as_str).unwrap().to_string()).collect();
        assert_eq!(who, ["second", "third"]);
    }

    #[test]
    fn a_panic_rolls_its_transaction_back() {
        let db = Connection::open_memory().unwrap();
        db.exec("CREATE TABLE t (n INTEGER)").unwrap();
        let r = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
            db.transaction(true, |c| -> Result<(), String> {
                c.execute("INSERT INTO t VALUES (1)", &[])?;
                panic!("in a transaction");
            })
        }));
        assert!(r.is_err());
        let db2 = db.clone();
        std::thread::spawn(move || db2.execute("INSERT INTO t VALUES (2)", &[]).unwrap()).join().unwrap();
        assert_eq!(db.scalar_int("SELECT SUM(n) FROM t", &[]).unwrap(), 2);
    }

    #[test]
    fn sqlite_transactions_savepoints_and_commit_hooks() {
        let db = Connection::open_memory().unwrap();
        db.exec("CREATE TABLE items (id INTEGER PRIMARY KEY AUTOINCREMENT, name TEXT NOT NULL);")
            .unwrap();

        let fired = Arc::new(Mutex::new(Vec::<String>::new()));
        let f_clone = Arc::clone(&fired);
        db.add_write_hook(Arc::new(move |tbl| {
            f_clone.lock().held().push(tbl.to_string());
        }));

        // Rolled back transaction must NOT fire hooks
        let res: Result<(), String> = db.transaction(true, |c| {
            c.execute("INSERT INTO items (name) VALUES (?)", &[SqlValue::from("rolled")])?;
            Err("abort".into())
        });
        assert!(res.is_err());
        assert_eq!(db.scalar_int("SELECT COUNT(*) FROM items", &[]).unwrap(), 0);
        assert!(fired.lock().held().is_empty());

        // Committed nested savepoint transaction fires hook once on outermost COMMIT
        db.transaction(true, |c| {
            c.execute("INSERT INTO items (name) VALUES (?)", &[SqlValue::from("kept")])?;
            let _: Result<(), String> = c.transaction(false, |inner| {
                inner.execute("INSERT INTO items (name) VALUES (?)", &[SqlValue::from("inner_abort")])?;
                Err("rollback inner".into())
            });
            Ok(())
        })
        .unwrap();
        assert_eq!(db.scalar_int("SELECT COUNT(*) FROM items", &[]).unwrap(), 1);
        assert_eq!(*fired.lock().held(), vec!["items".to_string()]);
    }

    /// Studio's SQL runner: rows with their columns as written, and nothing that changes the database.
    #[test]
    fn rows_as_json_and_read_only() {
        let db = Connection::open_memory().unwrap();
        db.exec("CREATE TABLE t (z INTEGER, a TEXT NOT NULL DEFAULT 'x'); INSERT INTO t (z) VALUES (1), (2), (3)").unwrap();
        let (rows, count) = db.query_json("SELECT z, a FROM t ORDER BY z", &[], 2, true).unwrap();
        assert_eq!((Json::Array(rows).to_json_string().as_str(), count), (r#"[{"z":1,"a":"x"},{"z":2,"a":"x"}]"#, 3));
        // (SQLite would stop reading at a NUL, and run half of it)
        assert!(db.query_json("SELECT z FROM t\0 WHERE z = 1", &[], 2, true).unwrap_err().contains("NUL"));
        for sql in ["DELETE FROM t", "INSERT INTO t (z) VALUES (4) RETURNING z", "CREATE TABLE u (n)", "PRAGMA user_version = 7", "WITH x AS (SELECT 1) DELETE FROM t"] {
            assert!(db.query_json(sql, &[], 10, true).is_err(), "{sql}");
        }
        assert_eq!(db.scalar_int("SELECT COUNT(*) FROM t", &[]).unwrap(), 3);
        db.execute("DELETE FROM t WHERE z = 1", &[]).expect("the app can write again");
        assert_eq!(db.query_log().last().unwrap().bindings, []);
        db.execute("DELETE FROM t WHERE z = ?", &[2.into()]).unwrap();
        assert_eq!(db.query_log().last().unwrap().bindings, [Json::Int(2)]);
        assert_eq!(Json::Array(db.columns("t").unwrap()).to_json_string(), r#"[{"name":"z","type":"INTEGER","nullable":true,"default":null,"pk":false},{"name":"a","type":"TEXT","nullable":false,"default":"'x'","pk":false}]"#);
        assert!(db.columns("no\" such").unwrap().is_empty());
    }

    /// What a person writes in Studio runs whole, or says where it stopped, and the app's connection stays as it was.
    #[test]
    fn a_script_of_a_person() {
        let db = Connection::open_memory().unwrap();
        let told = Arc::new(Mutex::new(Vec::new()));
        let t = told.clone();
        db.add_write_hook(Arc::new(move |table| t.lock().held().push(table.to_string())));
        let count = || db.scalar_int("SELECT COUNT(*) FROM t", &[]).unwrap();
        // The number is that of the rows changed, also when the last statement changes none
        assert_eq!(db.run_script("CREATE TABLE t (n INTEGER PRIMARY KEY); INSERT INTO t VALUES (1), (2);\n -- ü; more\n INSERT INTO t VALUES (3); /* é */ CREATE TABLE u (a); UPDATE t SET n = 9 WHERE n = 8;\n-- end"), Ok(3));
        assert_eq!((count(), db.list_tables().unwrap()), (3, vec!["t".to_string(), "u".to_string()]));
        assert_eq!((db.run_script("CREATE TABLE v (a)"), db.run_script("SELECT 1; SELECT 2")), (Ok(0), Ok(0)));
        assert_eq!(*told.lock().held(), ["t", "t"]);

        // It stops at the first that fails, and says which one
        let e = db.run_script("INSERT INTO t VALUES (4); INSERT INTO t VALUES (4); INSERT INTO t VALUES (5)").unwrap_err();
        assert!(e.starts_with("Statement 2: ") && count() == 4, "{e}");
        assert!(db.run_script("INSERT INTO nowhere VALUES (4)").unwrap_err().starts_with("no such table"));
        for empty in ["", " ;", "-- nothing", "/* x */"] {
            assert_eq!(db.run_script(empty), Err(NO_STATEMENT.to_string()), "{empty:?}");
        }
        assert_eq!(db.query("-- nothing", &[]), Err(NO_STATEMENT.to_string()));
        assert!(db.run_script("DELETE FROM t\0").unwrap_err().contains("NUL"));

        // A transaction ends with the script
        assert_eq!((db.run_script("BEGIN; DELETE FROM t WHERE n = 1; COMMIT"), count()), (Ok(1), 3));
        told.lock().held().clear();
        for open in ["BEGIN", "BEGIN; DELETE FROM t", "SAVEPOINT a; DELETE FROM t", "BEGIN; DELETE FROM t; DELETE FROM nowhere"] {
            let e = db.run_script(open).unwrap_err();
            assert!(e.contains("rolled back"), "{open}: {e}");
            assert_eq!(count(), 3, "{open}");
            db.transaction(true, |c| c.execute("UPDATE u SET a = 1", &[])).unwrap_or_else(|e| panic!("after {open}: {e}"));
        }
        assert_eq!(*told.lock().held(), ["u"; 4], "nobody is told of what was rolled back");
        // (but one that the app itself had open is the app's)
        db.exec("BEGIN").unwrap();
        assert_eq!(db.run_script("DELETE FROM t"), Ok(3));
        db.exec("ROLLBACK").unwrap();
        assert_eq!(count(), 3);
    }

    /// A hook that asks the database must not wait for the statement that it is told about.
    #[test]
    fn a_hook_can_ask_the_database() {
        let db = Connection::open_memory().unwrap();
        db.exec("CREATE TABLE a (n INTEGER); CREATE TABLE log (what TEXT)").unwrap();
        let other = db.clone();
        db.add_write_hook(Arc::new(move |t| {
            if t != "log" {
                other.execute("INSERT INTO log VALUES (?)", &[t.into()]).unwrap();
            }
        }));
        let (tx, done) = std::sync::mpsc::channel();
        let d = db.clone();
        std::thread::spawn(move || {
            d.execute("INSERT INTO a VALUES (1)", &[]).unwrap();
            d.exec("DELETE FROM a").unwrap();
            tx.send(()).unwrap();
        });
        done.recv_timeout(Duration::from_secs(5)).expect("the hook and the statement waited for each other");
        assert_eq!(db.scalar_int("SELECT COUNT(*) FROM log", &[]).unwrap(), 2);
    }

    #[test]
    fn after_commit_waits_and_goes_with_its_transaction() {
        let db = Connection::open_memory().unwrap();
        db.exec("CREATE TABLE t (n INTEGER)").unwrap();
        let said = Arc::new(Mutex::new(Vec::new()));
        let say = |c: &Connection, what: &'static str| {
            let (said, c2) = (said.clone(), c.clone());
            c.after_commit(move || {
                // (from another thread: it sees only what is committed)
                let n = std::thread::spawn(move || c2.scalar_int("SELECT COUNT(*) FROM t", &[]).unwrap()).join().unwrap();
                said.lock().held().push((what, n));
            })
            .unwrap();
        };
        say(&db, "at once");
        db.transaction(true, |c| {
            say(c, "outer");
            c.execute("INSERT INTO t VALUES (1)", &[])?;
            let undone: Result<(), String> = c.transaction(false, |c| {
                c.transaction(false, |c| Ok(say(c, "inside what is undone")))?;
                Err("no".into())
            });
            assert!(undone.is_err());
            c.transaction(false, |c| Ok(say(c, "inner")))?;
            assert_eq!(said.lock().held().len(), 1);
            Ok(())
        })
        .unwrap();
        let gone: Result<(), String> = db.transaction(true, |c| {
            say(c, "rolled back");
            Err("no".into())
        });
        assert!(gone.is_err());
        db.after_commit(|| panic!("in after_commit")).unwrap();
        db.transaction(true, |_| Ok(())).unwrap();
        assert_eq!(*said.lock().held(), [("at once", 0), ("outer", 1), ("inner", 1)]);
    }

    #[test]
    fn values_and_their_types() {
        let json = |t: &str| SqlValue::from_json(&Json::parse(t).unwrap());
        let text = |t: &str| SqlValue::Text(t.into());
        assert_eq!(["null", "true", "-7", "1.5", "\"é\"", "[1,{\"a\":null}]"].map(json), [SqlValue::Null, SqlValue::Int(1), SqlValue::Int(-7), SqlValue::Float(1.5), text("é"), text("[1,{\"a\":null}]")]);
        assert_eq!([SqlValue::from(Some("x")), None::<i64>.into(), (&"y".to_string()).into(), 'z'.to_string().into(), i32::MIN.into()], [text("x"), SqlValue::Null, text("y"), text("z"), SqlValue::Int(-2147483648)]);
        let numbers = |v: SqlValue| (v.as_i64(), v.as_f64());
        assert_eq!(numbers(SqlValue::Int(7)), (Some(7), Some(7.0)));
        assert_eq!(numbers(SqlValue::Float(-7.9)), (Some(-7), Some(-7.9)));
        assert_eq!((numbers(text(" 7 ")), numbers(text("7.5")), numbers(text("x")), numbers(SqlValue::Null)), ((Some(7), Some(7.0)), (None, Some(7.5)), (None, None), (None, None)));

        // What goes in comes out: the smallest number, a NUL inside a text, bytes that are no text
        let db = Connection::open_memory().unwrap();
        db.exec("CREATE TABLE t (a, b, c, d, e)").unwrap();
        let row = [SqlValue::Null, SqlValue::Int(i64::MIN), SqlValue::Float(0.1), text("é\0🫖"), SqlValue::Blob(vec![0, 255])];
        db.execute("INSERT INTO t VALUES (?, ?, ?, ?, ?)", &row).unwrap();
        assert_eq!(db.query_one("SELECT * FROM t", &[]).unwrap().unwrap().into_values().collect::<Vec<_>>(), row);
        let one = |c: &str| (db.scalar_int(&format!("SELECT {c} FROM t"), &[]).unwrap(), db.scalar_string(&format!("SELECT {c} FROM t"), &[]).unwrap());
        assert_eq!([one("a"), one("b"), one("c"), one("'12'"), one("e")], [(0, None), (i64::MIN, Some(i64::MIN.to_string())), (0, Some("0.1".into())), (12, Some("12".into())), (0, None)]);
        assert_eq!((db.scalar_int("SELECT a FROM t WHERE 0", &[]), db.scalar_string("SELECT a FROM t WHERE 0", &[])), (Ok(0), Ok(None)));
        assert_eq!(db.select_one::<Json>("SELECT b, a FROM t", &[]).unwrap().map(|j| j.to_json_string()), Some(format!("{{\"a\":null,\"b\":{}}}", i64::MIN)));
        assert_eq!(db.select_one::<Json>("SELECT b FROM t WHERE 0", &[]), Ok(None));
        for e in [db.execute("DELETE FROM t\0", &[]).map(drop), db.query("SELECT 1\0", &[]).map(drop), db.exec("DELETE FROM t\0")] {
            assert!(e.unwrap_err().contains("NUL"));
        }
        assert_eq!(db.scalar_int("SELECT COUNT(*) FROM t", &[]), Ok(1));
    }

    /// Of a long statement the log has the start, cut between two characters.
    #[test]
    fn a_long_statement_in_the_log() {
        let db = Connection::open_memory().unwrap();
        for before in ["SELECT 1 -- ", "SELECT 1 --  "] {
            db.clear_query_log();
            db.query(&format!("{before}{}", "é".repeat(250_000)), &[]).unwrap();
            let log = db.query_log();
            assert!(log.len() == 1 && (399_999..=400_001).contains(&log[0].sql.len()) && log[0].sql.ends_with('é'), "{}", log[0].sql.len());
        }
        for i in 0..205 {
            db.query("SELECT ?", &[SqlValue::Int(i)]).unwrap();
        }
        let log = db.query_log();
        assert_eq!((log.len(), log[199].bindings[0].as_i64()), (200, Some(204)));
    }
}
