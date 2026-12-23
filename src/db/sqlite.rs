//! Native SQLite3 C-ABI Driver (zero external crates; optional `--no-default-features` fallback).
//! Features: WAL mode, foreign keys, busy timeout, prepared statements, nested SAVEPOINT transactions,
//! commit-deferred table write hooks (for `live()` auto-tracking), and SQL profiler query log.

use std::collections::BTreeMap;
#[cfg(feature = "sqlite")]
use std::ffi::{CStr, CString};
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

#[cfg(all(test, feature = "sqlite"))]
thread_local! {
    /// Every statement that this thread has given to SQLite, with those that are no question of the app
    static ASKED: std::cell::RefCell<Vec<String>> = const { std::cell::RefCell::new(Vec::new()) };
}

#[cfg(all(test, feature = "sqlite"))]
pub(crate) fn take_asked() -> Vec<String> {
    ASKED.with(|a| std::mem::take(&mut *a.borrow_mut()))
}

/// Whether what this thread asks is kept, for Studio.
#[cfg(all(test, feature = "sqlite"))]
pub(crate) fn is_watched() -> bool {
    WATCHED.with(|w| w.borrow().is_some())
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

    /// What a statement is going to do, one call for each thing: `(user data, what, table, …)`
    pub type Authorizer = unsafe extern "C" fn(*mut c_void, c_int, *const c_char, *const c_char, *const c_char, *const c_char) -> c_int;

    pub const SQLITE_DELETE: c_int = 9;
    pub const SQLITE_INSERT: c_int = 18;
    pub const SQLITE_TRANSACTION: c_int = 22;
    pub const SQLITE_UPDATE: c_int = 23;
    pub const SQLITE_SAVEPOINT: c_int = 32;

    unsafe extern "C" {
        pub fn sqlite3_stmt_readonly(stmt: *mut Sqlite3Stmt) -> c_int;
        pub fn sqlite3_progress_handler(db: *mut Sqlite3, steps: c_int, ask: Option<unsafe extern "C" fn(*mut c_void) -> c_int>, data: *mut c_void);
        pub fn sqlite3_set_authorizer(db: *mut Sqlite3, ask: Option<Authorizer>, data: *mut c_void) -> c_int;
    }

    pub const SQLITE_TRANSIENT: isize = -1;
}

struct InnerDb {
    #[cfg(feature = "sqlite")]
    raw: *mut ffi::Sqlite3,
    /// What SQLite says that the statement does which it reads just now
    #[cfg(feature = "sqlite")]
    seen: Arc<Mutex<Seen>>,
    /// Which file is open, as another one may take its place, and whether that was said
    #[cfg(feature = "sqlite")]
    file: Opened,
    tx_depth: usize,
    /// Whether `transaction` has begun one: SQLite can end it by itself when something goes wrong
    begun: bool,
    /// The thread whose transaction is open: nobody else's statements may run until it ends
    tx_owner: Option<std::thread::ThreadId>,
    /// The thread that makes another file as a start leaves it: the connection stays its own between its transactions too.
    preparing: Option<std::thread::ThreadId>,
    /// The tables that were written to in the transaction that is open
    pending_write_tables: Vec<String>,
    /// What waits for its end: how deep the transaction was that it came from (0 when it doesn't matter how it ends), and
    /// what to do
    after_commit: Vec<(usize, AfterCommit)>,
    write_hooks: Vec<WriteHook>,
    query_log: Vec<QueryLogEntry>,
    told: Told,
    /// Changes with each write to the tables of roles and permissions, and with what could have undone one
    #[cfg(feature = "sqlite")]
    access: u64,
    /// The same when the transaction that is open began: what others may know meanwhile
    #[cfg(feature = "sqlite")]
    access_before: u64,
    /// What makes Lyn's own tables, and runs the app's migrations: again when another file is in the place of this one
    prepares: Vec<(&'static str, Prepare)>,
}

type Prepare = Arc<dyn Fn(&Connection) -> Result<(), String> + Send + Sync>;

/// The tables that a statement writes to, and whether it is a `ROLLBACK`.
#[cfg(feature = "sqlite")]
#[derive(Default)]
struct Seen {
    /// Something that was written is taken back, by a `ROLLBACK` or to a savepoint
    undone: bool,
    tables: Vec<String>,
    rollback: bool,
}

/// Who is to hear of what happened. They are told when the database is free again, as they may ask it something themselves.
#[derive(Default)]
struct Told {
    hooks: Vec<WriteHook>,
    tables: Vec<String>,
    after: Vec<AfterCommit>,
}

impl Told {
    fn tell(self) {
        for table in &self.tables {
            self.hooks.iter().for_each(|h| h(table));
        }
        self.after.into_iter().for_each(run_after);
    }
}

/// How far a statement went in its text, and how many rows it changed.
#[cfg(feature = "sqlite")]
struct Ran {
    end: usize,
    changed: usize,
}

/// The file of a connection, by its number on the disk: one that is moved, deleted or restored from a backup isn't the
/// file that is open any more, and what is written into that one is lost.
#[cfg(feature = "sqlite")]
#[derive(Default)]
struct Opened {
    path: String,
    wal: bool,
    id: Option<(u64, u64)>,
    /// Its `-wal` and `-shm`, which must never be read as those of another file
    beside: [Option<(u64, u64)>; 2],
}

#[cfg(feature = "sqlite")]
impl Opened {
    #[cfg(unix)]
    fn id_of(path: &str) -> Option<(u64, u64)> {
        use std::os::unix::fs::MetadataExt;
        std::fs::metadata(path).ok().map(|m| (m.dev(), m.ino()))
    }
    // (Windows doesn't let anybody replace a file that is open)
    #[cfg(not(unix))]
    fn id_of(_: &str) -> Option<(u64, u64)> {
        None
    }
    fn beside(&self) -> [(String, Option<(u64, u64)>); 2] {
        ["-wal", "-shm"].map(|end| {
            let path = format!("{}{}", self.path, end);
            let id = Self::id_of(&path);
            (path, id)
        })
    }
}

/// Ends the statements of a connection when their time is up, for as long as this is there.
#[cfg(feature = "sqlite")]
struct Until {
    raw: *mut ffi::Sqlite3,
    end: Box<Instant>,
    limit: Duration,
}

#[cfg(feature = "sqlite")]
impl Until {
    fn new(raw: *mut ffi::Sqlite3, limit: Duration) -> Self {
        unsafe extern "C" fn over(end: *mut std::ffi::c_void) -> std::ffi::c_int {
            // SAFETY: `Until` has it, and takes this function away before it goes
            (Instant::now() >= unsafe { *end.cast::<Instant>() }).into()
        }
        let end = Box::new(Instant::now() + limit);
        unsafe { ffi::sqlite3_progress_handler(raw, 10_000, Some(over), std::ptr::from_ref::<Instant>(&end).cast_mut().cast()) };
        Self { raw, end, limit }
    }
    fn why(&self, e: String) -> String {
        if e == "interrupted" && Instant::now() >= *self.end { format!("It was stopped, as it took more than {} seconds", self.limit.as_secs_f32()) } else { e }
    }
}

#[cfg(feature = "sqlite")]
impl Drop for Until {
    fn drop(&mut self) {
        unsafe { ffi::sqlite3_progress_handler(self.raw, 0, None, std::ptr::null_mut()) };
    }
}

/// How long a statement may take that a person wrote in Studio: one without an end would hold a core, or the whole app.
pub(crate) const PATIENCE: Duration = Duration::from_secs(10);

/// What a statement gets after SQLite gave up its transaction, by an error that the app went past.
#[cfg(feature = "sqlite")]
const ENDED: &str = "SQLite ended this transaction after an error in it, so nothing of it is saved, and nothing more can be written in it";

impl InnerDb {
    /// Whether a transaction is open, be it one that the app began with SQL of its own.
    fn is_open(&self) -> bool {
        #[cfg(feature = "sqlite")]
        return self.tx_depth > 0 || !self.raw.is_null() && unsafe { ffi::sqlite3_get_autocommit(self.raw) } == 0;
        #[cfg(not(feature = "sqlite"))]
        false
    }

    /// No transaction is open (any more). After a rollback, what waited for a commit never happens.
    fn ended(&mut self, committed: bool) {
        let tables = std::mem::take(&mut self.pending_write_tables);
        if committed && !tables.is_empty() {
            self.told.hooks = self.write_hooks.clone();
            for table in tables {
                if !self.told.tables.contains(&table) {
                    self.told.tables.push(table);
                }
            }
        }
        let after = std::mem::take(&mut self.after_commit);
        self.told.after.extend(after.into_iter().filter(|a| committed || a.0 == 0).map(|a| a.1));
    }

    /// Runs the first statement of a text (see `run_locked`). Others hear of the tables that it changed as soon as no
    /// transaction is open.
    #[cfg(feature = "sqlite")]
    fn run(&mut self, sql: &CStr, params: &[SqlValue], read_only: bool, each: &mut dyn FnMut(&[String], Vec<SqlValue>)) -> Result<Option<Ran>, String> {
        let raw = self.raw;
        if self.begun && unsafe { ffi::sqlite3_get_autocommit(raw) } != 0 {
            return Err(ENDED.to_string());
        }
        let total = || unsafe { ffi::sqlite3_total_changes(raw) };
        let (before, was_open) = (total(), self.is_open());
        *self.seen.lock().held() = Seen::default();
        let end = run_locked(raw, sql, params, read_only, each);
        let seen = std::mem::take(&mut *self.seen.lock().held());
        // (`changes` is still that of an earlier statement after one that changes no rows)
        let ended = was_open && unsafe { ffi::sqlite3_get_autocommit(raw) } != 0 && end.is_err();
        if total() != before && seen.tables.iter().any(|t| t.starts_with("lyn_")) || seen.undone || ended {
            self.access += 1;
        }
        let wrote = end.is_ok() && total() != before;
        for table in seen.tables.into_iter().filter(|_| wrote) {
            if !self.pending_write_tables.contains(&table) {
                self.pending_write_tables.push(table);
            }
        }
        if !self.is_open() {
            // (an error can end a transaction too)
            self.ended(end.is_ok() && !seen.rollback);
        }
        Ok(end?.map(|end| Ran { end, changed: if wrote { unsafe { ffi::sqlite3_changes(raw) as usize } } else { 0 } }))
    }

    /// Opens the file again when another one is in its place: one that was restored, or made anew. Says whether it did.
    #[cfg(feature = "sqlite")]
    fn follow(&mut self) -> Result<bool, String> {
        if self.file.path.is_empty() || self.is_open() {
            return Ok(false); // (what began in the old file ends there)
        }
        let now = Opened::id_of(&self.file.path);
        if now.is_some() && now == self.file.id && !self.raw.is_null() {
            if self.file.beside.contains(&None) {
                self.file.beside = self.file.beside().map(|b| b.1);
            }
            return Ok(false);
        }
        if self.file.id.is_none() && !self.raw.is_null() {
            (self.file.id, self.file.beside) = (now, self.file.beside().map(|b| b.1)); // (SQLite makes it with the first write)
            return Ok(false);
        }
        if now.is_none() {
            return Err(format!("The database file {} is gone", self.file.path));
        }
        // SAFETY: no statement is left of it: each is ended by the call that made it. (It is closed first: the locks of a
        // process on a file end with the first of its connections that closes it)
        unsafe { ffi::sqlite3_close(std::mem::replace(&mut self.raw, std::ptr::null_mut())) };
        // What the old file left would be read as the new one's. A new -wal is somebody's who opened the new file before
        let left = self.file.beside();
        if left[0].1.is_some() && left[0].1 == self.file.beside[0] {
            left.iter().for_each(|(path, _)| drop(std::fs::remove_file(path)));
        }
        self.raw = open_file(&self.file.path, self.file.wal, &self.seen)?;
        self.access += 1;
        (self.file.id, self.file.beside) = (now, self.file.beside().map(|b| b.1));
        eprintln!("[lyn] {} is another file now, so it was opened again. Its tables are made again; what the app's setup saves in it comes with the next start", self.file.path);
        Ok(true)
    }

    /// Runs all statements of a text, up to one that fails: how many ran, how many rows they changed, and what went wrong.
    #[cfg(feature = "sqlite")]
    fn run_all(&mut self, sql: &CStr) -> (usize, usize, Option<String>) {
        let (mut at, mut done, mut changed) = (0, 0, 0);
        loop {
            match self.run(&sql[at..], &[], false, &mut |_, _| {}) {
                Ok(Some(ran)) => (at, done, changed) = (at + ran.end, done + 1, changed + ran.changed),
                Ok(None) => return (done, changed, None),
                Err(e) => return (done, changed, Some(e)),
            }
        }
    }
}

/// SQLite asks whether a statement may do what it is going to do. It always may: this only notes the tables.
#[cfg(feature = "sqlite")]
unsafe extern "C" fn note(seen: *mut std::ffi::c_void, what: std::ffi::c_int, name: *const std::ffi::c_char, _: *const std::ffi::c_char, _: *const std::ffi::c_char, _: *const std::ffi::c_char) -> std::ffi::c_int {
    if !name.is_null() && matches!(what, ffi::SQLITE_DELETE | ffi::SQLITE_INSERT | ffi::SQLITE_UPDATE | ffi::SQLITE_TRANSACTION | ffi::SQLITE_SAVEPOINT) {
        // SAFETY: `InnerDb` has this lock for as long as its connection is open, and SQLite's names end with a zero byte
        let (seen, name) = unsafe { (&*seen.cast::<Mutex<Seen>>(), CStr::from_ptr(name).to_string_lossy()) };
        let mut seen = seen.lock().held();
        if matches!(what, ffi::SQLITE_TRANSACTION | ffi::SQLITE_SAVEPOINT) {
            seen.undone |= name == "ROLLBACK";
            seen.rollback |= what == ffi::SQLITE_TRANSACTION && name == "ROLLBACK";
        } else if !name.starts_with("sqlite_") {
            seen.tables.push(name.into_owned());
        }
    }
    ffi::SQLITE_OK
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
        let seen: Arc<Mutex<Seen>> = Arc::default();
        let raw = open_file(path, wal, &seen)?;
        // (by its whole path: the app may go to another folder)
        let whole = if path.is_empty() || path == ":memory:" { String::new() } else { std::path::absolute(path).map_or_else(|_| path.to_string(), |p| p.to_string_lossy().into_owned()) };
        let mut file = Opened { id: Opened::id_of(&whole), path: whole, wal, ..Default::default() };
        file.beside = file.beside().map(|b| b.1);
        Ok(Self {
            inner: Arc::new(Mutex::new(InnerDb {
                raw,
                seen,
                file,
                tx_depth: 0,
                begun: false,
                tx_owner: None,
                preparing: None,
                pending_write_tables: Vec::new(),
                after_commit: Vec::new(),
                write_hooks: Vec::new(),
                query_log: Vec::new(),
                told: Told::default(),
                access: 0,
                access_before: 0,
                prepares: Vec::new(),
            })),
            free: Arc::new(Condvar::new()),
            path: path.to_string(),
        })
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
        #[cfg(feature = "sqlite")]
        if g.follow()? && !g.prepares.is_empty() {
            // (others wait until it is as a start leaves it)
            let prepares = g.prepares.clone();
            (g.tx_owner, g.preparing) = (Some(me), Some(me));
            drop(g);
            for (_, f) in prepares {
                if let Err(e) = f(self) {
                    eprintln!("[lyn] {} isn't as the app needs it: {}", self.path, crate::dev::mask::message(&e));
                }
            }
            let mut g = self.inner.lock().held();
            (g.tx_owner, g.preparing) = (None, None);
            drop(g);
            self.free.notify_all();
            return self.lock();
        }
        Ok(g)
    }

    /// Does something to the database that every start does, such as making a table that isn't there. It is done again when
    /// another file takes the place of this one while the app runs. `f` must not wait for whoever may be asking then. Of
    /// several with one name, the last counts.
    pub(crate) fn prepare(&self, name: &'static str, f: impl Fn(&Connection) -> Result<(), String> + Send + Sync + 'static) -> Result<(), String> {
        f(self)?;
        let mut g = self.inner.lock().held();
        match g.prepares.iter_mut().find(|p| p.0 == name) {
            Some(p) => p.1 = Arc::new(f),
            None => g.prepares.push((name, Arc::new(f))),
        }
        Ok(())
    }

    /// Does something with the database, and then tells whoever is to hear of it.
    #[cfg(feature = "sqlite")]
    fn with<R>(&self, f: impl FnOnce(&mut InnerDb) -> Result<R, String>) -> Result<R, String> {
        let mut g = self.lock()?;
        let r = f(&mut g);
        let told = std::mem::take(&mut g.told);
        drop(g);
        told.tell();
        r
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
        let (text, start) = (as_sqlite_reads(sql)?, Instant::now());
        self.with(|g| {
            let (_, _, problem) = g.run_all(&text);
            record_log(g, sql, &[], millis(start), 0);
            problem.map_or(Ok(()), Err)
        })
    }

    #[cfg(not(feature = "sqlite"))]
    pub fn exec(&self, _sql: &str) -> Result<(), String> {
        Err("SQLite feature disabled".to_string())
    }

    /// Runs a parameterized query returning rows (`Vec<Row>`). Rejects NUL bytes in SQL (H-22).
    #[cfg(feature = "sqlite")]
    pub fn query(&self, sql: &str, params: &[SqlValue]) -> Result<Vec<Row>, String> {
        let (text, start) = (as_sqlite_reads(sql)?, Instant::now());
        self.with(|g| {
            let mut rows = Vec::new();
            g.run(&text, params, false, &mut |names, values| rows.push(names.iter().cloned().zip(values).collect::<Row>()))?.ok_or(NO_STATEMENT)?;
            record_log(g, sql, params, millis(start), rows.len());
            Ok(rows)
        })
    }

    #[cfg(not(feature = "sqlite"))]
    pub fn query(&self, _sql: &str, _params: &[SqlValue]) -> Result<Vec<Row>, String> {
        Err("SQLite feature disabled".to_string())
    }

    /// The rows for a person to look at, as JSON objects with the columns in the order of the statement: the first `keep` of
    /// them, and how many rows there are. Bytes that are no text say so. With `read_only` the statement can't change the
    /// database, whatever it says.
    pub fn query_json(&self, sql: &str, params: &[SqlValue], keep: usize, read_only: bool) -> Result<(Vec<Json>, usize), String> {
        self.query_json_within(sql, params, keep, read_only, None)
    }

    /// The same, stopped after `limit`.
    #[cfg(feature = "sqlite")]
    pub(crate) fn query_json_within(&self, sql: &str, params: &[SqlValue], keep: usize, read_only: bool, limit: Option<Duration>) -> Result<(Vec<Json>, usize), String> {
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
        let (text, start) = (as_sqlite_reads(sql)?, Instant::now());
        self.with(|g| {
            let (mut rows, mut count) = (Vec::new(), 0usize);
            {
                let _off = read_only.then(|| QueryOnly(g.raw));
                let until = limit.map(|l| Until::new(g.raw, l));
                if read_only && !QueryOnly::set(g.raw, c"PRAGMA query_only = ON") {
                    return Err("The database can't be made read-only".to_string());
                }
                g.run(&text, params, read_only, &mut |names, values| {
                    count += 1;
                    if rows.len() < keep {
                        rows.push(Json::from_pairs(names.iter().map(String::as_str).zip(values.iter().map(shown))));
                    }
                })
                .map_err(|e| until.as_ref().map_or(e.clone(), |u| u.why(e)))?
                .ok_or(NO_STATEMENT)?;
            }
            record_log(g, sql, params, millis(start), count);
            Ok((rows, count))
        })
    }

    /// Runs the statements that a person wrote, one after another, and gives how many rows they changed. A transaction that
    /// they leave open is rolled back, which is an error: everything the app writes later would be in it.
    #[cfg(feature = "sqlite")]
    pub(crate) fn run_script(&self, sql: &str, limit: Duration) -> Result<usize, String> {
        let (text, start) = (as_sqlite_reads(sql)?, Instant::now());
        self.with(|g| {
            let was_open = g.is_open();
            let until = Until::new(g.raw, limit);
            let (done, changed, problem) = g.run_all(&text);
            let problem = problem.map(|e| until.why(e));
            drop(until);
            let mut result = match problem {
                Some(e) if done > 0 => Err(format!("Statement {}: {}", done + 1, e)),
                Some(e) => Err(e),
                None if done == 0 => Err(NO_STATEMENT.to_string()),
                None => Ok(changed),
            };
            if g.is_open() && !was_open {
                // (when it fails too, what went wrong before is still what to say)
                let _ = g.run(c"ROLLBACK", &[], false, &mut |_, _| {});
                result = Err(match result {
                    Ok(_) => "The transaction was still open at the end, so it was rolled back: write its COMMIT too".to_string(),
                    Err(e) => format!("{e} (its transaction was rolled back)"),
                });
            }
            record_log(g, sql, &[], millis(start), changed);
            result
        })
    }

    #[cfg(not(feature = "sqlite"))]
    pub(crate) fn run_script(&self, _sql: &str, _limit: Duration) -> Result<usize, String> {
        Err("SQLite feature disabled".to_string())
    }

    #[cfg(not(feature = "sqlite"))]
    pub(crate) fn query_json_within(&self, _sql: &str, _params: &[SqlValue], _keep: usize, _read_only: bool, _limit: Option<Duration>) -> Result<(Vec<Json>, usize), String> {
        Err("SQLite feature disabled".to_string())
    }

    /// Another pair when the tables of roles and permissions may have changed: another connection, maybe of another process,
    /// wrote something, or this one wrote there. (It isn't among the questions of the page.) `known`: the one before. While
    /// another thread has a transaction open, nobody waits for its end to hear that it is still the one that counts.
    #[cfg(feature = "sqlite")]
    pub(crate) fn access_version(&self, known: Option<(i64, u64)>) -> Result<(i64, u64), String> {
        {
            let g = self.inner.lock().held();
            let others = g.tx_depth > 0 && !g.raw.is_null() && g.tx_owner.is_some_and(|o| o != std::thread::current().id());
            if let Some(known) = known.filter(|v| others && v.1 == g.access_before) {
                let mut version = None;
                run_locked(g.raw, c"PRAGMA data_version", &[], false, &mut |_, v| version = v.first().and_then(SqlValue::as_i64))?;
                if version == Some(known.0) {
                    return Ok(known);
                }
            }
        }
        self.with(|g| {
            let mut version = 0;
            g.run(c"PRAGMA data_version", &[], false, &mut |_, v| version = v.first().and_then(SqlValue::as_i64).unwrap_or(0))?;
            Ok((version, g.access))
        })
    }

    #[cfg(not(feature = "sqlite"))]
    pub(crate) fn access_version(&self, _known: Option<(i64, u64)>) -> Result<(i64, u64), String> {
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
        let (text, start) = (as_sqlite_reads(sql)?, Instant::now());
        self.with(|g| {
            let ran = g.run(&text, params, false, &mut |_, _| {})?.ok_or(NO_STATEMENT)?;
            let last_id = unsafe { ffi::sqlite3_last_insert_rowid(g.raw) };
            record_log(g, sql, params, millis(start), ran.changed);
            Ok((ran.changed, last_id))
        })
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
            #[cfg(feature = "sqlite")]
            if d == 0 {
                g.access_before = g.access;
            }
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

        if depth == 0 {
            self.inner.lock().held().begun = true;
        }
        let val = f(self)?; // (an error rolls back)
        let commit_sql = if depth == 0 {
            "COMMIT".to_string()
        } else {
            format!("RELEASE SAVEPOINT lyn_sp_{}", depth)
        };
        if depth == 0 {
            let mut g = self.inner.lock().held();
            #[cfg(feature = "sqlite")]
            if unsafe { ffi::sqlite3_get_autocommit(g.raw) } != 0 {
                return Err(ENDED.to_string());
            }
            g.begun = false; // (it is to end now)
        }
        self.exec(&commit_sql)?;
        open.done = true;
        self.end_transaction(depth, true);
        Ok(val)
    }

    /// Does something once what was written is there for everyone: after the commit of the outermost transaction that this
    /// thread has open, or at once without one. It never happens when that transaction is rolled back, or the one inside it
    /// that asked. A panic in it is logged, as the data is saved already.
    pub fn after_commit(&self, f: impl FnOnce() + Send + 'static) -> Result<(), String> {
        let mut g = self.lock()?;
        if g.is_open() {
            let depth = g.tx_depth.max(1);
            g.after_commit.push((depth, Box::new(f)));
            return Ok(());
        }
        drop(g);
        run_after(Box::new(f));
        Ok(())
    }

    /// Does something once this thread has no transaction open here, however that ended: at once without one.
    pub(crate) fn when_free(&self, f: impl FnOnce() + Send + 'static) {
        let mut g = self.inner.lock().held();
        // (another thread's: whatever `f` runs here waits for its end)
        if g.is_open() && g.tx_owner.is_none_or(|o| o == std::thread::current().id()) {
            g.after_commit.push((0, Box::new(f)));
            return;
        }
        drop(g);
        f();
    }

    /// Leaves a transaction. After the outermost, other threads may go on, and whoever waited for its end is told.
    fn end_transaction(&self, depth: usize, committed: bool) {
        let mut g = self.inner.lock().held();
        g.tx_depth = depth;
        g.begun &= depth > 0;
        if committed {
            // (from here on it goes with the transaction around it)
            g.after_commit.iter_mut().for_each(|a| a.0 = a.0.min(depth.max(1)));
        } else {
            g.after_commit.retain(|a| a.0 <= depth);
        }
        if depth > 0 {
            return;
        }
        g.ended(committed);
        g.tx_owner = g.preparing;
        let told = std::mem::take(&mut g.told);
        drop(g);
        self.free.notify_all();
        told.tell();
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

/// Opens a file for `InnerDb`, set up as every connection of Lyn is.
#[cfg(feature = "sqlite")]
fn open_file(path: &str, wal: bool, seen: &Arc<Mutex<Seen>>) -> Result<*mut ffi::Sqlite3, String> {
    // (there may be several: which one it is helps more than what is wrong with it)
    open_raw(path, wal, seen).map_err(|e| format!("The database {:?} can't be opened: {}", path, e))
}

#[cfg(feature = "sqlite")]
fn open_raw(path: &str, wal: bool, seen: &Arc<Mutex<Seen>>) -> Result<*mut ffi::Sqlite3, String> {
    let cpath = CString::new(path).map_err(|_| "Database path contains NUL byte")?;
    let mut raw: *mut ffi::Sqlite3 = std::ptr::null_mut();
    let flags = ffi::SQLITE_OPEN_READWRITE | ffi::SQLITE_OPEN_CREATE | ffi::SQLITE_OPEN_FULLMUTEX;
    let mut rc = unsafe { ffi::sqlite3_open_v2(cpath.as_ptr(), &mut raw, flags, std::ptr::null()) };
    if raw.is_null() {
        return Err(format!("sqlite3_open_v2 failed ({})", rc));
    }
    let run = |sql: &CStr| unsafe { ffi::sqlite3_exec(raw, sql.as_ptr(), None, std::ptr::null_mut(), std::ptr::null_mut()) };
    if rc == ffi::SQLITE_OK {
        rc = run(c"PRAGMA foreign_keys = ON; PRAGMA busy_timeout = 5000;");
    }
    if rc == ffi::SQLITE_OK {
        // (only reading tells whether it is a database at all, or a damaged one. One that is busy is another matter)
        rc = match run(c"PRAGMA schema_version") {
            bad @ (11 | 14 | 26) => bad,
            _ => rc,
        };
    }
    if rc != ffi::SQLITE_OK {
        let why = unsafe { CStr::from_ptr(ffi::sqlite3_errmsg(raw)) }.to_string_lossy().into_owned();
        unsafe { ffi::sqlite3_close(raw) };
        return Err(why);
    }
    if wal && path != ":memory:" {
        run(c"PRAGMA journal_mode = WAL; PRAGMA synchronous = NORMAL;");
    }
    unsafe { ffi::sqlite3_set_authorizer(raw, Some(note), Arc::as_ptr(seen).cast_mut().cast()) };
    Ok(raw)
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

/// A text as SQLite reads it: up to a zero byte. With one in the middle it would run half of it.
#[cfg(feature = "sqlite")]
fn as_sqlite_reads(sql: &str) -> Result<CString, String> {
    CString::new(sql).map_err(|_| "SQL contains forbidden NUL byte (H-22)".to_string())
}

#[cfg(feature = "sqlite")]
fn millis(since: Instant) -> f64 {
    since.elapsed().as_secs_f64() * 1000.0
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
fn run_locked(raw: *mut ffi::Sqlite3, sql: &CStr, params: &[SqlValue], read_only: bool, each: &mut dyn FnMut(&[String], Vec<SqlValue>)) -> Result<Option<usize>, String> {
    use std::ffi::{c_char, c_int, c_void};

    #[cfg(test)]
    ASKED.with(|a| a.borrow_mut().push(sql.to_string_lossy().into_owned()));
    let mut stmt: *mut ffi::Sqlite3Stmt = std::ptr::null_mut();
    let mut tail: *const c_char = std::ptr::null();
    // (-1: up to its zero byte. With a length, SQLite would copy all that is left of a script for each of its statements)
    let rc = unsafe { ffi::sqlite3_prepare_v2(raw, sql.as_ptr(), -1, &mut stmt, &mut tail) };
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

    /// An error can end a transaction in SQLite itself: what the app writes after it is part of nothing, so it isn't saved.
    #[test]
    fn a_transaction_that_sqlite_ended() {
        let db = Connection::open_memory().unwrap();
        db.exec("CREATE TABLE t (n INTEGER UNIQUE); CREATE TRIGGER no BEFORE INSERT ON t WHEN NEW.n < 0 BEGIN SELECT RAISE(ROLLBACK, 'below zero'); END").unwrap();
        let count = || db.scalar_int("SELECT COUNT(*) FROM t", &[]).unwrap();
        for bad in ["INSERT OR ROLLBACK INTO t VALUES (1)", "INSERT INTO t VALUES (-1)"] {
            let mut after = Vec::new();
            let r = db.transaction(true, |c| {
                c.execute("INSERT INTO t VALUES (1)", &[])?;
                assert!(c.execute(bad, &[]).is_err());
                after.push(c.execute("INSERT INTO t VALUES (2)", &[]).map(drop));
                after.push(c.query("SELECT 1", &[]).map(drop));
                after.push(c.transaction(true, |c| c.execute("INSERT INTO t VALUES (3)", &[])).map(drop));
                Ok(())
            });
            after.push(r);
            assert!(after.iter().all(|r| r.as_ref().is_err_and(|e| e == ENDED)), "{bad}: {after:?}");
            assert_eq!(count(), 0, "{bad}");
        }
        // Inside another one the same, for both
        let r = db.transaction(true, |c| {
            assert!(c.transaction(true, |c| c.execute("INSERT INTO t VALUES (-1)", &[])).is_err());
            c.execute("INSERT INTO t VALUES (4)", &[])
        });
        assert_eq!((r.map(drop), count()), (Err(ENDED.to_string()), 0));
        // An error that ends only its statement leaves the transaction, and the next one is all right
        db.transaction(true, |c| {
            c.execute("INSERT INTO t VALUES (1)", &[])?;
            assert!(c.execute("INSERT INTO t VALUES (1)", &[]).is_err());
            c.execute("INSERT INTO t VALUES (2)", &[])
        })
        .unwrap();
        assert_eq!(count(), 2);
    }

    /// Another file in the place of the database is the database: nothing is written into the one that is gone.
    #[cfg(unix)]
    #[test]
    fn a_file_that_is_replaced() {
        let dir = crate::temp::Temp::new("lyn db replaced");
        let path = dir.join("app.sqlite");
        let file = path.to_str().unwrap();
        let count = |db: &Connection| db.scalar_int("SELECT COUNT(*) FROM t", &[]);
        let make = |path: &std::path::Path, rows: i64| {
            let db = Connection::open_sqlite(path.to_str().unwrap(), true).unwrap();
            db.exec("CREATE TABLE t (n INTEGER)").unwrap();
            (0..rows).for_each(|n| assert_eq!(db.execute("INSERT INTO t VALUES (?)", &[n.into()]).unwrap().0, 1));
            db
        };
        let db = make(&path, 3);
        let heard = Arc::new(Mutex::new(0));
        let h = heard.clone();
        db.add_write_hook(Arc::new(move |_| *h.lock().held() += 1));
        assert_eq!(count(&db), Ok(3));
        // (closed, a backup is one file)
        drop(make(&dir.join("backup.sqlite"), 7));
        std::fs::rename(dir.join("backup.sqlite"), &path).unwrap();
        assert!(std::path::Path::new(&format!("{file}-wal")).metadata().unwrap().len() > 0, "that of the old file is still there");
        assert_eq!(count(&db), Ok(7));
        db.execute("INSERT INTO t VALUES (8)", &[]).unwrap();
        assert_eq!((count(&Connection::open_sqlite(file, true).unwrap()), *heard.lock().held()), (Ok(8), 1));
        assert_eq!(db.scalar_string("PRAGMA integrity_check", &[]), Ok(Some("ok".into())));
        // A transaction ends where it began, or not at all
        let _ = db.transaction(true, |c| {
            c.execute("INSERT INTO t VALUES (9)", &[])?;
            std::fs::rename(&path, dir.join("moved.sqlite")).unwrap();
            c.execute("INSERT INTO t VALUES (10)", &[])
        });
        // While there is none, an error; and the next one is found
        for r in [count(&db).map(drop), db.transaction(true, |_| Ok(())), db.execute("INSERT INTO t VALUES (1)", &[]).map(drop)] {
            assert_eq!(r, Err(format!("The database file {file} is gone")));
        }
        let new = make(&path, 1);
        assert_eq!(count(&db), Ok(1));
        // (its -wal is in use by another connection, and stays)
        new.execute("INSERT INTO t VALUES (2)", &[]).unwrap();
        assert_eq!((count(&db), count(&new)), (Ok(2), Ok(2)));
    }

    /// What each start makes is there in another file too: Lyn's own tables, the migrations, and who may do everything.
    #[cfg(unix)]
    #[test]
    fn what_a_start_makes_is_made_again() {
        use crate::auth::{AuthManager, Permissions};
        use crate::cache::DatabaseCache;
        let dir = crate::temp::Temp::new("lyn db made again");
        let path = dir.join("app.sqlite");
        let db = Connection::open_sqlite(path.to_str().unwrap(), true).unwrap();
        let mut auth = AuthManager::with_database("0123456789abcdef0123456789abcdef", false, &db).unwrap();
        auth.password_rounds = 10_000;
        let perms = Permissions::new();
        perms.attach_db(db.clone()).unwrap();
        perms.define("teapots.fill", "Fill a teapot", "", "", "index.lynrs");
        perms.give_all("console").unwrap();
        let (queue, cache, live) = (crate::queue::Queue::with_sqlite(db.clone()).unwrap(), DatabaseCache::new(db.clone()).unwrap(), crate::live::LiveHub::new());
        live.use_database(&db).unwrap();
        for _ in 0..3 {
            DatabaseCache::new(db.clone()).unwrap(); // (an app may make one for each request)
        }
        assert_eq!(db.inner.lock().held().prepares.len(), 8);
        assert_eq!(db.columns("_lyn_jobs").unwrap().len(), 20);
        let (seen, made) = (Arc::new(Mutex::new(0)), Permissions::new());
        let s = seen.clone();
        let (running, asked) = (Arc::new(std::sync::atomic::AtomicBool::new(false)), std::sync::atomic::Ordering::SeqCst);
        let r = running.clone();
        db.prepare("the app's", move |db| {
            *s.lock().held() += 1;
            db.transaction(true, |_| Ok(()))?; // (its end doesn't let others in)
            r.store(true, asked);
            std::thread::sleep(Duration::from_millis(300));
            db.transaction(true, |db| db.exec("CREATE TABLE IF NOT EXISTS teapots (id INTEGER)"))
        })
        .unwrap();
        // (one that fails is said, and keeps nobody from the database)
        let first = Mutex::new(true);
        db.prepare("another", move |_| if std::mem::take(&mut *first.lock().held()) { Ok(()) } else { Err("no".into()) }).unwrap();
        // A new file, and then one from before the queue had all its columns
        for (turn, old) in ["CREATE TABLE t (n INTEGER)", "CREATE TABLE _lyn_jobs (id INTEGER PRIMARY KEY AUTOINCREMENT, queue TEXT NOT NULL DEFAULT 'default', name TEXT NOT NULL, payload TEXT NOT NULL, owner_id TEXT, unique_key TEXT, priority INTEGER NOT NULL DEFAULT 0, status TEXT NOT NULL DEFAULT 'pending', attempts INTEGER NOT NULL DEFAULT 0, max_attempts INTEGER NOT NULL DEFAULT 3, available_at INTEGER NOT NULL DEFAULT 0, reserved_until INTEGER NOT NULL DEFAULT 0, progress_pct INTEGER NOT NULL DEFAULT 0, progress_msg TEXT NOT NULL DEFAULT '', result TEXT, last_error TEXT)"].iter().enumerate() {
            let next = dir.join("next.sqlite");
            Connection::open_sqlite(next.to_str().unwrap(), false).unwrap().exec(old).unwrap();
            std::fs::rename(&next, &path).unwrap();
            // (many ask at once, and none finds a table missing)
            running.store(false, asked);
            std::thread::scope(|s| {
                s.spawn(|| {
                    while !running.load(asked) {
                        std::thread::yield_now();
                    }
                    assert_eq!(db.scalar_int("SELECT COUNT(*) FROM teapots", &[]), Ok(0), "asked while it is made");
                });
                for n in 0..4 {
                    let (auth, queue, cache, live, perms, db) = (&auth, &queue, &cache, &live, &perms, &db);
                    s.spawn(move || {
                        assert!(perms.check(Some("console"), "anything"));
                        auth.create_user_with_password(&(n + 1).to_string(), &format!("{n}@example.com"), "Ada", "coffee and tea", vec![]).unwrap();
                        queue.dispatch("fill", Json::Null, Default::default()).unwrap();
                        cache.put(&n.to_string(), "1", None).unwrap();
                        live.publish("teapots", Json::Null);
                        assert_eq!(db.scalar_int("SELECT COUNT(*) FROM teapots", &[]), Ok(0));
                    });
                }
            });
            let count = |table: &str| db.scalar_int(&format!("SELECT COUNT(*) FROM {table}"), &[]);
            assert_eq!(["users", "_lyn_jobs", "_lyn_cache", "_lyn_live", "_lyn_sessions", "_lyn_revoked_tokens"].map(|t| count(t).unwrap()), [4, 4, 4, 4, 0, 0]);
            assert_eq!(*seen.lock().held(), turn + 2, "once for each file");
            assert_eq!(perms.objects().iter().map(|o| o.label.clone()).collect::<Vec<_>>(), ["Fill a teapot"]);
        }
        made.attach_db(db.clone()).unwrap();
        assert!(made.check(Some("console"), "anything") && !made.check(Some("1"), "anything"), "it is in the file");
    }

    /// A statement without an end is stopped, whether it only reads or not.
    #[test]
    fn a_statement_without_an_end() {
        let db = Connection::open_memory().unwrap();
        db.exec("CREATE TABLE t (n INTEGER)").unwrap();
        const ENDLESS: &str = "WITH RECURSIVE x(n) AS (SELECT 1 UNION ALL SELECT n + 1 FROM x) SELECT n FROM x WHERE n < 0";
        let short = Duration::from_millis(200);
        let start = Instant::now();
        let read = db.query_json_within(ENDLESS, &[], 10, true, Some(short)).unwrap_err();
        let wrote = db.run_script(&format!("INSERT INTO t VALUES (1); BEGIN; INSERT INTO t VALUES (2); INSERT INTO t {ENDLESS}"), short).unwrap_err();
        assert!(start.elapsed() < Duration::from_secs(5));
        assert_eq!(read, "It was stopped, as it took more than 0.2 seconds");
        assert!(wrote.contains("It was stopped, as it took more than 0.2 seconds") && wrote.starts_with("Statement 4: "), "{wrote}");
        assert_eq!(db.scalar_int("SELECT SUM(n) FROM t", &[]), Ok(1), "and the app goes on");
        std::thread::sleep(short);
        assert_eq!(db.query_json("WITH RECURSIVE x(n) AS (SELECT 1 UNION ALL SELECT n + 1 FROM x WHERE n < 100000) SELECT n FROM x", &[], 1, true).unwrap().1, 100_000, "nobody else has that limit");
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
        assert_eq!(db.run_script("CREATE TABLE t (n INTEGER PRIMARY KEY); INSERT INTO t VALUES (1), (2);\n -- ü; more\n INSERT INTO t VALUES (3); /* é */ CREATE TABLE u (a); UPDATE t SET n = 9 WHERE n = 8;\n-- end", PATIENCE), Ok(3));
        assert_eq!((count(), db.list_tables().unwrap()), (3, vec!["t".to_string(), "u".to_string()]));
        assert_eq!((db.run_script("CREATE TABLE v (a)", PATIENCE), db.run_script("SELECT 1; SELECT 2", PATIENCE)), (Ok(0), Ok(0)));
        assert_eq!(*told.lock().held(), ["t"], "once for all of the script");

        // It stops at the first that fails, and says which one
        let e = db.run_script("INSERT INTO t VALUES (4); INSERT INTO t VALUES (4); INSERT INTO t VALUES (5)", PATIENCE).unwrap_err();
        assert!(e.starts_with("Statement 2: ") && count() == 4, "{e}");
        assert!(db.run_script("INSERT INTO nowhere VALUES (4)", PATIENCE).unwrap_err().starts_with("no such table"));
        for empty in ["", " ;", "-- nothing", "/* x */"] {
            assert_eq!(db.run_script(empty, PATIENCE), Err(NO_STATEMENT.to_string()), "{empty:?}");
        }
        assert_eq!(db.query("-- nothing", &[]), Err(NO_STATEMENT.to_string()));
        assert!(db.run_script("DELETE FROM t\0", PATIENCE).unwrap_err().contains("NUL"));

        // A transaction ends with the script
        assert_eq!((db.run_script("BEGIN; DELETE FROM t WHERE n = 1; COMMIT", PATIENCE), count()), (Ok(1), 3));
        told.lock().held().clear();
        for open in ["BEGIN", "BEGIN; DELETE FROM t", "SAVEPOINT a; DELETE FROM t", "BEGIN; DELETE FROM t; DELETE FROM nowhere"] {
            let e = db.run_script(open, PATIENCE).unwrap_err();
            assert!(e.contains("rolled back"), "{open}: {e}");
            assert_eq!(count(), 3, "{open}");
            db.transaction(true, |c| c.execute("INSERT INTO u VALUES (1)", &[])).unwrap_or_else(|e| panic!("after {open}: {e}"));
        }
        assert_eq!(*told.lock().held(), ["u"; 4], "nobody is told of what was rolled back");
        // (but one that the app itself had open is the app's)
        db.exec("BEGIN").unwrap();
        assert_eq!(db.run_script("DELETE FROM t", PATIENCE), Ok(3));
        db.exec("ROLLBACK").unwrap();
        assert_eq!(count(), 3);
    }

    type Way = (&'static str, fn(&Connection, &str) -> bool);

    /// Everything that runs a statement.
    const WAYS: [Way; 5] = [
        ("exec", |db, sql| db.exec(sql).is_ok()),
        ("execute", |db, sql| db.execute(sql, &[]).is_ok()),
        ("query", |db, sql| db.query(sql, &[]).is_ok()),
        ("query_json", |db, sql| db.query_json(sql, &[], 10, false).is_ok()),
        ("run_script", |db, sql| db.run_script(sql, PATIENCE).is_ok()),
    ];

    fn who_hears(db: &Connection) -> impl Fn() -> Vec<String> {
        let told = Arc::new(Mutex::new(Vec::new()));
        let t = told.clone();
        db.add_write_hook(Arc::new(move |table| t.lock().held().push(table.to_string())));
        move || {
            let mut all = std::mem::take(&mut *told.lock().held());
            all.sort();
            all
        }
    }

    /// Whoever watches a table hears of each statement that changed a row of it, however it is written.
    #[test]
    fn which_tables_a_statement_changed() {
        for (way, run) in WAYS {
            let db = Connection::open_memory().unwrap();
            db.exec(
                "CREATE TABLE orders (id INTEGER PRIMARY KEY, item TEXT);
                 CREATE TABLE lines (id INTEGER PRIMARY KEY, of_order INTEGER REFERENCES orders ON DELETE CASCADE);
                 CREATE TABLE \"a table\" (k TEXT PRIMARY KEY) WITHOUT ROWID;
                 CREATE TABLE log (what TEXT);
                 CREATE TRIGGER noted AFTER UPDATE ON orders BEGIN INSERT INTO log VALUES (new.item); END",
            )
            .unwrap();
            let heard = who_hears(&db);
            for (sql, works, tables) in [
                ("INSERT INTO orders (id, item) VALUES (1, 'DELETE FROM lines')", true, &["orders"][..]),
                ("insert into main.ORDERS (id) values (7), (8) returning id", true, &["orders"]),
                // (the lines of the order that was there go with it)
                ("REPLACE INTO \"orders\" (id, item) VALUES (7, 'b')", true, &["lines", "orders"]),
                ("/* first */ -- INSERT\n INSERT INTO [lines] (of_order) VALUES (7);", true, &["lines"]),
                ("WITH x AS (SELECT 'k' AS k) INSERT INTO `a table` SELECT k FROM x", true, &["a table"]),
                ("DELETE FROM \"a table\";", true, &["a table"]),
                ("UPDATE orders SET item = 'c' WHERE id = 7", true, &["log", "orders"]),
                ("DELETE FROM orders WHERE id = 7", true, &["lines", "orders"]),
                // Nothing changed
                ("INSERT OR IGNORE INTO orders (id) VALUES (8)", true, &[]),
                ("UPDATE orders SET item = 'd' WHERE id = 700", true, &[]),
                ("SELECT * FROM orders", true, &[]),
                ("CREATE TABLE more (a)", true, &[]),
                ("DROP TABLE more", true, &[]),
                ("INSERT INTO orders (id) VALUES (9), (9)", false, &[]),
                ("INSERT INTO nowhere VALUES (1)", false, &[]),
                ("DELETE FROM orders;", true, &["lines", "orders"]),
            ] {
                assert_eq!((run(&db, sql), heard()), (works, tables.iter().map(|t| t.to_string()).collect()), "{way}: {sql}");
            }
            assert_eq!(db.scalar_int("SELECT COUNT(*) FROM orders", &[]), Ok(0), "{way}");
        }
        // Of a text with many statements, what was done before one that fails
        let db = Connection::open_memory().unwrap();
        let heard = who_hears(&db);
        db.exec("CREATE TABLE a (n UNIQUE); CREATE TABLE b (n); INSERT INTO a VALUES (1); INSERT INTO b VALUES (1); INSERT INTO a VALUES (2)").unwrap();
        assert_eq!(heard(), ["a", "b"]);
        assert!(db.exec("DELETE FROM b; INSERT INTO a VALUES (2)").unwrap_err().contains("UNIQUE"));
        assert_eq!(heard(), ["b"]);
        assert_eq!((db.exec(""), db.exec("-- nothing")), (Ok(()), Ok(())));
    }

    /// A transaction that the app began with SQL of its own counts too: nobody hears of a write before its end, nor of one
    /// that was rolled back, and what waits for the commit goes the same way.
    #[test]
    fn a_transaction_begun_by_hand() {
        // (a person's script ends its transactions itself)
        for (way, run) in WAYS.into_iter().filter(|w| w.0 != "run_script") {
            let db = Connection::open_memory().unwrap();
            db.exec("CREATE TABLE t (n INTEGER PRIMARY KEY); INSERT INTO t VALUES (0)").unwrap();
            let heard = who_hears(&db);
            for (statements, kept) in [
                ("BEGIN; INSERT INTO t VALUES (1); COMMIT", true),
                ("BEGIN IMMEDIATE; INSERT INTO t VALUES (2); SELECT 1; END TRANSACTION", true),
                ("SAVEPOINT a; INSERT INTO t VALUES (3); RELEASE a", true),
                ("BEGIN; INSERT INTO t VALUES (4); ROLLBACK", false),
                ("BEGIN; INSERT INTO t VALUES (4); /* COMMIT */ ROLLBACK TRANSACTION;", false),
                ("BEGIN; INSERT INTO t VALUES (5); SAVEPOINT a; INSERT INTO t VALUES (6); ROLLBACK TO a; COMMIT", true),
                // An error that leaves it open, and one that ends it
                ("BEGIN; INSERT INTO t VALUES (7); INSERT INTO t VALUES (0); COMMIT", true),
                ("BEGIN; INSERT INTO t VALUES (8); INSERT OR ROLLBACK INTO t VALUES (0)", false),
            ] {
                let later = Arc::new(Mutex::new(0));
                let all: Vec<&str> = statements.split(';').collect();
                for (i, sql) in all.iter().enumerate() {
                    assert_eq!((heard(), *later.lock().held()), (vec![], 0), "{way}, before {sql} of {statements}");
                    if run(&db, sql) && i == 1 {
                        let later = later.clone();
                        db.after_commit(move || *later.lock().held() += 1).unwrap();
                    }
                }
                assert!(!db.is_left_open(), "{way}: {statements}");
                let n = usize::from(kept);
                assert_eq!((heard(), *later.lock().held()), (vec!["t".to_string(); n], n), "{way}: {statements}");
                // (what was rolled back isn't told later either)
                db.exec("SELECT 1").unwrap();
                assert_eq!((heard(), *later.lock().held()), (vec![], n), "{way}: {statements}");
            }
        }
        // The same in one text
        let db = Connection::open_memory().unwrap();
        let heard = who_hears(&db);
        db.exec("CREATE TABLE t (n); BEGIN; INSERT INTO t VALUES (1); COMMIT; BEGIN; DELETE FROM t; ROLLBACK").unwrap();
        assert_eq!((heard(), db.scalar_int("SELECT COUNT(*) FROM t", &[])), (vec!["t".to_string()], Ok(1)));
        assert_eq!((db.run_script("BEGIN; DELETE FROM t; COMMIT", PATIENCE), heard()), (Ok(1), vec!["t".to_string()]));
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
