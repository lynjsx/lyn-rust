//! Durable Background Job Queue (`Queue`) backed by SQLite `_lyn_jobs` (with in-memory fallback).
//! Features:
//! - Atomic job claiming, priority queues, delayed jobs, `unique_key` deduplication
//! - Crash-safe worker leases, exponential backoff retries, dead-letter recovery (`failed`, `retry`, `forget`)
//! - Live UI job progress tracking (`JobContext::progress()`, `job_progress(id)`)
//! - Owner-authorized `Queue::job_guard()` for live progress subscriptions (H-19).

use std::collections::BTreeMap;
use std::panic::{catch_unwind, AssertUnwindSafe};
use std::sync::mpsc::RecvTimeoutError;
use std::sync::{Arc, Mutex, RwLock};
use std::time::{Duration, Instant};

use crate::db::{Connection, Row, SqlValue};
use crate::http::middleware::{in_secs, now_unix};
use crate::http::request::Request;
use crate::json::Json;
use crate::live::LiveHub;
use crate::sync::Held;

#[derive(Debug, Clone)]
pub struct JobRecord {
    pub id: i64,
    pub queue: String,
    pub name: String,
    pub payload: Json,
    /// Why the payload in the table can't be read, if it can't: such a job fails without having run
    pub payload_problem: Option<String>,
    pub owner_id: Option<String>,
    pub unique_key: Option<String>,
    pub priority: i32,
    pub status: String, // "pending", "reserved", "completed", "failed"
    pub attempts: u32,
    pub max_attempts: u32,
    pub available_at: u64,
    pub reserved_until: u64,
    pub progress_pct: u8,
    pub progress_msg: String,
    pub result: Option<Json>,
    pub last_error: Option<String>,
    /// When it was put in the queue, taken by a worker, and changed last, in Unix seconds (0: before the queue noted it)
    pub created_at: u64,
    pub reserved_at: u64,
    pub updated_at: u64,
    /// The worker that has it
    pub reserved_by: Option<String>,
}

#[derive(Debug, Clone)]
pub struct DispatchOptions {
    pub queue: String,
    pub priority: i32,
    pub delay_secs: u64,
    pub max_attempts: u32,
    pub unique_key: Option<String>,
    pub owner_id: Option<String>,
}

impl Default for DispatchOptions {
    fn default() -> Self {
        Self {
            queue: "default".to_string(),
            priority: 0,
            delay_secs: 0,
            max_attempts: 3,
            unique_key: None,
            owner_id: None,
        }
    }
}

pub struct JobContext {
    pub job_id: i64,
    queue: Queue,
    /// The error that visitors may read
    told: Mutex<Option<String>>,
}

/// What pages can read of a job that failed. The reason may hold a path, SQL or an address: it is in the terminal, in Studio
/// and in `last_error`.
const FAILED: &str = "The job failed";
const AGAIN: &str = "It didn't work, and is tried again";

impl JobContext {
    pub fn progress(&self, pct: u8, message: &str, result: Option<Json>) {
        self.queue.update_progress(self.job_id, pct.min(100), message, result);
    }

    /// An error whose text is for whoever follows the job: `return Err(ctx.for_visitors("The file has no rows"))`. Of other
    /// errors pages only get to know that the job failed.
    pub fn for_visitors(&self, message: impl Into<String>) -> String {
        let message = message.into();
        *self.told.lock().held() = Some(message.clone());
        message
    }

    /// Takes what the job was given out of the queue, as it has secrets and isn't needed again.
    pub fn forget_payload(&self) {
        match &self.queue.inner.db {
            None => {
                if let Some(j) = self.queue.jobs().jobs.get_mut(&self.job_id) {
                    j.payload = Json::Null;
                }
            }
            Some(db) => {
                or_say(db.execute("UPDATE _lyn_jobs SET payload = 'null' WHERE id = ?", &[SqlValue::Int(self.job_id)]));
            }
        }
    }
}

pub type JobHandler = Arc<dyn Fn(&JobContext, &Json) -> Result<Json, String> + Send + Sync>;

#[derive(Default)]
struct Memory {
    next_id: i64,
    jobs: BTreeMap<i64, JobRecord>,
}

struct QueueInner {
    /// Where the jobs are: in a database, where other processes can work on them too, or else in `memory`
    db: Option<Connection>,
    memory: Mutex<Memory>,
    handlers: RwLock<BTreeMap<String, JobHandler>>,
    live: RwLock<Option<LiveHub>>,
    /// How jobs went that the database couldn't be told yet
    unsaved: Mutex<Vec<Note>>,
}

/// How a job went: its number, and what its row gets.
#[derive(Clone, PartialEq)]
struct Note {
    job: i64,
    values: Vec<SqlValue>,
}

/// How long a job is its worker's. The worker takes it again before that, for as long as the job runs.
const LEASE_SECS: u64 = 60;
const RENEW_EVERY: Duration = Duration::from_secs(20);
/// How long a worker waits for a database that is away when a job ends, before it goes on and tries again later. The job is
/// this worker's for longer than that
const NOTE_WAITS: Duration = if cfg!(test) { Duration::from_secs(1) } else { Duration::from_secs(30) };

#[derive(Clone)]
pub struct Queue {
    inner: Arc<QueueInner>,
}

impl Default for Queue {
    fn default() -> Self {
        Self::memory()
    }
}

/// A job in `_lyn_jobs`.
fn record(r: &Row) -> JobRecord {
    let int = |k: &str| r.get(k).and_then(SqlValue::as_i64).unwrap_or(0);
    let text = |k: &str| r.get(k).and_then(SqlValue::as_str).map(str::to_string);
    let payload = text("payload").ok_or_else(|| "it isn't text".to_string()).and_then(|s| Json::parse(&s).map_err(|e| e.to_string()));
    let (status, last_error) = (text("status").unwrap_or_default(), text("last_error"));
    // (before 0.5 the reason was in it)
    let said = |before: &str| last_error.as_ref().is_some_and(|e| text("progress_msg").as_deref() == Some(&format!("{before}: {e}")));
    let progress_msg = if said("Failed") { Some(FAILED.into()) } else if said("Retrying after error") { Some(AGAIN.into()) } else { text("progress_msg") };
    JobRecord {
        id: int("id"),
        queue: text("queue").unwrap_or_default(),
        name: text("name").unwrap_or_default(),
        payload_problem: payload.as_ref().err().map(|e| format!("What the job was given can't be read: {e}")),
        payload: payload.unwrap_or(Json::Null),
        owner_id: text("owner_id"),
        unique_key: text("unique_key"),
        priority: int("priority") as i32,
        status,
        attempts: int("attempts") as u32,
        max_attempts: int("max_attempts").max(1) as u32,
        available_at: int("available_at").max(0) as u64,
        reserved_until: int("reserved_until").max(0) as u64,
        progress_pct: int("progress_pct").clamp(0, 100) as u8,
        progress_msg: progress_msg.unwrap_or_default(),
        result: text("result").and_then(|s| Json::parse(&s).ok()),
        last_error,
        created_at: int("created_at").max(0) as u64,
        reserved_at: int("reserved_at").max(0) as u64,
        updated_at: int("updated_at").max(0) as u64,
        reserved_by: text("reserved_by"),
    }
}

/// How this process names itself in a job it has.
fn me() -> String {
    format!("pid {}", std::process::id())
}

/// The columns that came later, for tables that are older.
const LATER: [(&str, &str); 4] = [("created_at", "INTEGER NOT NULL DEFAULT 0"), ("reserved_at", "INTEGER NOT NULL DEFAULT 0"), ("updated_at", "INTEGER NOT NULL DEFAULT 0"), ("reserved_by", "TEXT")];

fn optional(v: Option<&str>) -> SqlValue {
    v.map_or(SqlValue::Null, SqlValue::from)
}

/// What a database said no to; the queue goes on.
fn or_say<T: Default>(r: Result<T, String>) -> T {
    r.unwrap_or_else(|e| {
        crate::sync::say_now_and_then(&format!("the job queue: {}", crate::dev::mask::message(&e)));
        T::default()
    })
}

const STOPPED: &str = "It stopped without an answer, as the app did";

impl Queue {
    fn of(db: Option<Connection>) -> Self {
        Self { inner: Arc::new(QueueInner { db, memory: Mutex::new(Memory { next_id: 1, ..Default::default() }), handlers: Default::default(), live: Default::default(), unsaved: Default::default() }) }
    }

    pub fn memory() -> Self {
        Self::of(None)
    }

    fn tables(db: &Connection) -> Result<(), String> {
        db.exec(
            r#"
            CREATE TABLE IF NOT EXISTS _lyn_jobs (
                id INTEGER PRIMARY KEY AUTOINCREMENT,
                queue TEXT NOT NULL DEFAULT 'default',
                name TEXT NOT NULL,
                payload TEXT NOT NULL,
                owner_id TEXT,
                unique_key TEXT,
                priority INTEGER NOT NULL DEFAULT 0,
                status TEXT NOT NULL DEFAULT 'pending',
                attempts INTEGER NOT NULL DEFAULT 0,
                max_attempts INTEGER NOT NULL DEFAULT 3,
                available_at INTEGER NOT NULL DEFAULT 0,
                reserved_until INTEGER NOT NULL DEFAULT 0,
                progress_pct INTEGER NOT NULL DEFAULT 0,
                progress_msg TEXT NOT NULL DEFAULT '',
                result TEXT,
                last_error TEXT
            );
            CREATE INDEX IF NOT EXISTS _lyn_jobs_next ON _lyn_jobs (status, queue);
            "#,
        )?;
        db.transaction(true, |db| {
            let have = db.columns("_lyn_jobs")?;
            LATER.iter().filter(|(c, _)| !have.iter().any(|h| h["name"].as_str() == Some(c))).try_for_each(|(c, ty)| db.exec(&format!("ALTER TABLE _lyn_jobs ADD COLUMN {} {}", c, ty)))
        })
    }

    pub fn with_sqlite(db: Connection) -> Result<Self, String> {
        db.prepare("queue", Self::tables)?;
        Ok(Self::of(Some(db)))
    }

    pub fn attach_live(&self, live: LiveHub) {
        *self.inner.live.write().held() = Some(live);
    }

    pub fn register(
        &self,
        job_name: impl Into<String>,
        handler: impl Fn(&JobContext, &Json) -> Result<Json, String> + Send + Sync + 'static,
    ) {
        self.inner.handlers.write().held().insert(job_name.into(), Arc::new(handler));
    }

    fn jobs(&self) -> std::sync::MutexGuard<'_, Memory> {
        self.inner.memory.lock().held()
    }

    /// The jobs that `end` of a query on `_lyn_jobs` selects.
    fn select(db: &Connection, end: &str, params: &[SqlValue]) -> Result<Vec<JobRecord>, String> {
        Ok(db.query(&format!("SELECT * FROM _lyn_jobs {}", end), params)?.iter().map(record).collect())
    }

    /// Dispatches a background job (honoring `unique_key` deduplication and `delay_secs`).
    pub fn dispatch(&self, name: &str, payload: Json, opts: DispatchOptions) -> Result<i64, String> {
        let mut job = JobRecord {
            id: 0,
            queue: opts.queue,
            name: name.to_string(),
            payload,
            payload_problem: None,
            owner_id: opts.owner_id,
            unique_key: opts.unique_key,
            priority: opts.priority,
            status: "pending".to_string(),
            attempts: 0,
            max_attempts: opts.max_attempts.max(1),
            available_at: in_secs(opts.delay_secs),
            reserved_until: 0,
            progress_pct: 0,
            progress_msg: "Queued".to_string(),
            result: None,
            last_error: None,
            created_at: now_unix(),
            reserved_at: 0,
            updated_at: now_unix(),
            reserved_by: None,
        };
        let Some(db) = &self.inner.db else {
            let mut m = self.jobs();
            if let Some(j) = m.jobs.values().find(|j| job.unique_key.is_some() && j.unique_key == job.unique_key && matches!(j.status.as_str(), "pending" | "reserved")) {
                return Ok(j.id);
            }
            job.id = m.next_id;
            m.next_id += 1;
            m.jobs.insert(job.id, job.clone());
            return Ok(job.id);
        };
        db.transaction(true, |db| {
            if let Some(key) = &job.unique_key {
                if let Some(j) = Self::select(db, "WHERE unique_key = ? AND status IN ('pending', 'reserved') LIMIT 1", &[key.as_str().into()])?.first() {
                    return Ok(j.id);
                }
            }
            let (_, id) = db.execute(
                "INSERT INTO _lyn_jobs (queue, name, payload, owner_id, unique_key, priority, max_attempts, available_at, progress_msg, created_at, updated_at) VALUES (?, ?, ?, ?, ?, ?, ?, ?, 'Queued', ?, ?)",
                &[
                    job.queue.as_str().into(),
                    name.into(),
                    job.payload.to_json_string().into(),
                    optional(job.owner_id.as_deref()),
                    optional(job.unique_key.as_deref()),
                    SqlValue::Int(job.priority as i64),
                    SqlValue::Int(job.max_attempts as i64),
                    SqlValue::Int(job.available_at as i64),
                    SqlValue::Int(job.created_at as i64),
                    SqlValue::Int(job.created_at as i64),
                ],
            )?;
            Ok(id)
        })
    }

    /// Runs up to `max_jobs` jobs of `queue_name` that are due, one after another, and says how many it ran. One that fails
    /// or panics is tried again later, `max_attempts` times in all.
    pub fn work(&self, queue_name: &str, max_jobs: usize) -> usize {
        let mut processed = 0usize;
        while processed < max_jobs {
            self.write_notes();
            let Some(job) = &self.claim_next(queue_name) else { break };
            let handler = self.inner.handlers.read().held().get(&job.name).cloned();
            let ctx = JobContext { job_id: job.id, queue: self.clone(), told: Mutex::default() };
            let result = match handler {
                _ if job.payload_problem.is_some() => Err(job.payload_problem.clone().unwrap_or_default()),
                None => Err(format!("No handler registered for job '{}'", job.name)),
                Some(h) => std::thread::scope(|s| {
                    // Holds on to the job while it runs. (Dropping `done` ends this, also after a panic)
                    let (done, ended) = std::sync::mpsc::channel::<()>();
                    s.spawn(move || {
                        while let Err(RecvTimeoutError::Timeout) = ended.recv_timeout(RENEW_EVERY) {
                            self.renew(job);
                        }
                    });
                    let _done = done;
                    catch_unwind(AssertUnwindSafe(|| h(&ctx, &job.payload))).unwrap_or_else(|p| {
                        let why = p.downcast_ref::<String>().map(String::as_str).or_else(|| p.downcast_ref::<&str>().copied()).unwrap_or("no message");
                        Err(format!("It panicked: {}", why))
                    })
                }),
            };
            if let Err(e) = &result {
                eprintln!("[lyn] job {} ({}) failed: {}", job.id, job.name, crate::dev::mask::message(e));
            }
            let told = ctx.told.lock().held().take().filter(|t| result.as_ref().is_err_and(|e| e == t));
            self.finish(job, result, told);
            processed += 1;
        }
        processed
    }

    /// The next job that is due, which is this worker's from now on. One whose worker went away is due again.
    fn claim_next(&self, queue_name: &str) -> Option<JobRecord> {
        let now = now_unix();
        let Some(db) = &self.inner.db else {
            let mut m = self.jobs();
            for j in m.jobs.values_mut().filter(|j| j.status == "reserved" && j.reserved_until <= now && j.attempts >= j.max_attempts) {
                j.status = "failed".into();
                j.last_error = Some(STOPPED.into());
                j.progress_msg = FAILED.into();
            }
            let due = |j: &&mut JobRecord| j.queue == queue_name && ((j.status == "pending" && j.available_at <= now) || (j.status == "reserved" && j.reserved_until <= now));
            let job = m.jobs.values_mut().filter(due).max_by_key(|j| (j.priority, -j.id))?;
            job.status = "reserved".to_string();
            job.attempts += 1;
            job.reserved_until = now + LEASE_SECS;
            (job.reserved_at, job.updated_at, job.reserved_by) = (now, now, Some(me()));
            return Some(job.clone());
        };
        // (what this worker did isn't done again, also when the database says no to the note about it)
        let done = self.inner.unsaved.lock().held().iter().map(|n| n.job.to_string()).collect::<Vec<_>>().join(",");
        let due_now = format!("WHERE queue = ? AND ((status = 'pending' AND available_at <= ?) OR (status = 'reserved' AND reserved_until <= ?)) AND id NOT IN ({done}) ORDER BY priority DESC, id LIMIT 1");
        let due = [SqlValue::from(queue_name), SqlValue::Int(now as i64), SqlValue::Int(now as i64)];
        or_say(Self::select(db, &due_now, &due)).first()?; // (looking is cheaper than a transaction)
        or_say(db.transaction(true, |db| {
            db.execute(
                "UPDATE _lyn_jobs SET status = 'failed', last_error = ?, progress_msg = ?, updated_at = ? WHERE status = 'reserved' AND reserved_until <= ? AND attempts >= max_attempts",
                &[STOPPED.into(), FAILED.into(), SqlValue::Int(now as i64), SqlValue::Int(now as i64)],
            )?;
            let Some(mut job) = Self::select(db, &due_now, &due)?.pop() else { return Ok(None) };
            job.status = "reserved".to_string();
            job.attempts += 1;
            job.reserved_until = now + LEASE_SECS;
            db.execute(
                "UPDATE _lyn_jobs SET status = 'reserved', attempts = ?, reserved_until = ?, reserved_at = ?, updated_at = ?, reserved_by = ? WHERE id = ?",
                &[SqlValue::Int(job.attempts as i64), SqlValue::Int(job.reserved_until as i64), SqlValue::Int(now as i64), SqlValue::Int(now as i64), me().into(), SqlValue::Int(job.id)],
            )?;
            Ok(Some(job))
        }))
    }

    fn renew(&self, job: &JobRecord) {
        let until = now_unix() + LEASE_SECS;
        match &self.inner.db {
            None => {
                if let Some(j) = self.jobs().jobs.get_mut(&job.id) {
                    j.reserved_until = until;
                }
            }
            Some(db) => {
                or_say(db.execute(
                    "UPDATE _lyn_jobs SET reserved_until = ? WHERE id = ? AND status = 'reserved' AND attempts = ?",
                    &[SqlValue::Int(until as i64), SqlValue::Int(job.id), SqlValue::Int(job.attempts as i64)],
                ));
            }
        }
    }

    /// Writes down how a job went, unless somebody else has it by now. `told`: what visitors may read of its error.
    fn finish(&self, job: &JobRecord, result: Result<Json, String>, told: Option<String>) {
        let mut j = job.clone();
        match result {
            Ok(r) => {
                (j.status, j.progress_pct, j.progress_msg) = ("completed".into(), 100, "Completed".into());
                (j.result, j.last_error) = (Some(r), None);
            }
            // (what can't be read now can't be read later)
            Err(e) if job.attempts < job.max_attempts && job.payload_problem.is_none() => {
                j.status = "pending".into();
                j.available_at = now_unix() + 2u64.saturating_pow(job.attempts.min(8));
                j.progress_msg = AGAIN.into();
                j.last_error = Some(e);
            }
            Err(e) => {
                j.status = "failed".into();
                j.progress_msg = told.unwrap_or(FAILED.into());
                j.last_error = Some(e);
            }
        }
        match &self.inner.db {
            None => {
                if let Some(m) = self.jobs().jobs.get_mut(&job.id).filter(|m| m.status == "reserved" && m.attempts == job.attempts) {
                    let failed = j.status != "completed";
                    *m = JobRecord { progress_pct: if failed { m.progress_pct } else { 100 }, result: if failed { m.result.clone() } else { j.result }, payload: m.payload.clone(), updated_at: now_unix(), ..j };
                }
            }
            Some(_) => {
                let done = j.status == "completed";
                let result = j.result.as_ref().filter(|_| done).map(Json::to_json_string);
                self.inner.unsaved.lock().held().push(Note {
                    job: job.id,
                    values: vec![
                        j.status.as_str().into(),
                        SqlValue::Int(j.available_at as i64),
                        SqlValue::Int(done as i64),
                        j.progress_msg.as_str().into(),
                        optional(result.as_deref()),
                        optional(j.last_error.as_deref()),
                        SqlValue::Int(now_unix() as i64),
                        SqlValue::Int(job.id),
                        SqlValue::Int(job.attempts as i64),
                    ],
                });
                let until = Instant::now() + NOTE_WAITS;
                while !self.write_notes() && Instant::now() < until {
                    std::thread::sleep(Duration::from_millis(200));
                }
                return;
            }
        }
        self.tell(job.id);
    }

    /// Writes down how jobs went that the database couldn't be told before: without that they would run again, though they did
    /// what they do. Not of one that somebody else has by now. Whether nothing is left.
    pub(crate) fn write_notes(&self) -> bool {
        let Some(db) = &self.inner.db else { return true };
        // (each stays in the list until it is written: this process doesn't do such a job again meanwhile)
        let notes = self.inner.unsaved.lock().held().clone();
        for note in notes {
            // (when it was away for long, others saw a job without an answer)
            let sql = format!("UPDATE _lyn_jobs SET status = ?, available_at = ?, progress_pct = CASE WHEN ? THEN 100 ELSE progress_pct END, progress_msg = ?, result = COALESCE(?, result), last_error = ?, updated_at = ? WHERE id = ? AND attempts = ? AND (status = 'reserved' OR status = 'failed' AND last_error = '{STOPPED}')");
            match db.execute(&sql, &note.values) {
                Ok(_) => {
                    self.inner.unsaved.lock().held().retain(|n| *n != note);
                    self.tell(note.job);
                }
                Err(e) => crate::sync::say_now_and_then(&format!("how job {} went can't be written down yet: {}", note.job, crate::dev::mask::message(&e))),
            }
        }
        self.inner.unsaved.lock().held().is_empty()
    }

    /// Tells the pages that follow the job.
    fn tell(&self, id: i64) {
        let live = self.inner.live.read().held().clone();
        if let (Some(hub), Some(p)) = (live, self.job_progress(id)) {
            hub.publish(&format!("job.{}", id), p);
        }
    }

    pub fn update_progress(&self, id: i64, pct: u8, message: &str, result: Option<Json>) {
        match &self.inner.db {
            None => {
                if let Some(job) = self.jobs().jobs.get_mut(&id) {
                    job.progress_pct = pct;
                    job.progress_msg = message.to_string();
                    job.updated_at = now_unix();
                    job.result = result.or(job.result.take());
                }
            }
            Some(db) => {
                let result = result.map(|r| r.to_json_string());
                or_say(db.execute(
                    "UPDATE _lyn_jobs SET progress_pct = ?, progress_msg = ?, result = COALESCE(?, result), updated_at = ? WHERE id = ?",
                    &[SqlValue::Int(pct as i64), message.into(), optional(result.as_deref()), SqlValue::Int(now_unix() as i64), SqlValue::Int(id)],
                ));
            }
        }
        self.tell(id);
    }

    /// A job, by its id.
    pub fn find(&self, id: i64) -> Option<JobRecord> {
        match &self.inner.db {
            None => self.jobs().jobs.get(&id).cloned(),
            Some(db) => or_say(Self::select(db, "WHERE id = ?", &[SqlValue::Int(id)])).pop(),
        }
    }

    pub fn job_progress(&self, id: i64) -> Option<Json> {
        let j = self.find(id)?;
        let mut obj = Json::object();
        obj.insert("id", Json::Int(j.id));
        obj.insert("name", Json::from(j.name));
        obj.insert("status", Json::from(j.status));
        obj.insert("progress", Json::Int(j.progress_pct as i64));
        obj.insert("message", Json::from(j.progress_msg.as_str()));
        if let Some(r) = j.result {
            obj.insert("result", r);
        }
        if j.last_error.is_some() {
            obj.insert("error", Json::from(j.progress_msg));
        }
        Some(obj)
    }

    /// Returns a job record if it exists and (when `owner` is `Some`) belongs to that owner.
    pub fn progress_for_owner(&self, id: i64, owner: Option<&str>) -> Option<JobRecord> {
        self.find(id).filter(|j| owner.is_none() || j.owner_id.is_none() || j.owner_id.as_deref() == owner)
    }

    /// Returns the most recent jobs belonging to `owner` (most recent first).
    pub fn recent_for_owner(&self, owner: &str, limit: usize) -> Vec<JobRecord> {
        match &self.inner.db {
            None => self.jobs().jobs.values().rev().filter(|j| j.owner_id.as_deref().is_none_or(|o| o == owner)).take(limit).cloned().collect(),
            Some(db) => or_say(Self::select(db, "WHERE owner_id = ? OR owner_id IS NULL ORDER BY id DESC LIMIT ?", &[owner.into(), SqlValue::Int(limit as i64)])),
        }
    }

    /// Owner-authorized live channel guard for `job.{id}` channels (H-19):
    /// denies guests and users who do not own the job!
    pub fn job_guard(&self) -> impl Fn(&Request, &str) -> bool + Send + Sync + 'static {
        let q = self.clone();
        move |req: &Request, channel: &str| {
            let id = channel.strip_prefix("job.").and_then(|id| id.parse().ok());
            let (Some(user), Some(id)) = (req.user_id.as_deref(), id) else { return false };
            q.find(id).is_some_and(|j| j.owner_id.as_deref() == Some(user))
        }
    }

    /// The latest jobs, the newest first.
    pub fn recent(&self, limit: usize) -> Vec<JobRecord> {
        match &self.inner.db {
            None => self.jobs().jobs.values().rev().take(limit).cloned().collect(),
            Some(db) => or_say(Self::select(db, "ORDER BY id DESC LIMIT ?", &[SqlValue::Int(limit as i64)])),
        }
    }

    /// The names of the queues that have jobs.
    pub fn queues(&self) -> Vec<String> {
        let names: std::collections::BTreeSet<String> = match &self.inner.db {
            None => self.jobs().jobs.values().map(|j| j.queue.clone()).collect(),
            Some(db) => or_say(db.query("SELECT DISTINCT queue FROM _lyn_jobs", &[])).iter().filter_map(|r| r.get("queue")?.as_str().map(str::to_string)).collect(),
        };
        names.into_iter().collect()
    }

    pub fn failed(&self) -> Vec<JobRecord> {
        match &self.inner.db {
            None => self.jobs().jobs.values().filter(|j| j.status == "failed").cloned().collect(),
            Some(db) => or_say(Self::select(db, "WHERE status = 'failed' ORDER BY id", &[])),
        }
    }

    pub fn retry(&self, id: i64) -> bool {
        match &self.inner.db {
            None => {
                let mut m = self.jobs();
                let Some(job) = m.jobs.get_mut(&id).filter(|j| j.status == "failed") else { return false };
                (job.status, job.attempts, job.available_at, job.last_error, job.updated_at) = ("pending".into(), 0, now_unix(), None, now_unix());
                true
            }
            Some(db) => {
                or_say(db.execute(
                    "UPDATE _lyn_jobs SET status = 'pending', attempts = 0, available_at = ?, last_error = NULL, updated_at = ? WHERE id = ? AND status = 'failed'",
                    &[SqlValue::Int(now_unix() as i64), SqlValue::Int(now_unix() as i64), SqlValue::Int(id)],
                )).0 > 0
            }
        }
    }

    pub fn forget(&self, id: i64) -> bool {
        match &self.inner.db {
            None => self.jobs().jobs.remove(&id).is_some(),
            Some(db) => or_say(db.execute("DELETE FROM _lyn_jobs WHERE id = ?", &[SqlValue::Int(id)])).0 > 0,
        }
    }

    /// Why its jobs can't be reached now, if they can't. (The other questions answer with nothing then, and say it in the log.)
    pub(crate) fn check(&self) -> Result<(), String> {
        self.inner.db.as_ref().map_or(Ok(()), |db| db.query("SELECT 1 FROM _lyn_jobs LIMIT 1", &[]).map(drop))
    }

    pub fn stats_json(&self) -> Json {
        let now = now_unix();
        let name = |status: &str, later: bool| if status == "pending" && later { "delayed" } else { status }.to_string();
        let mut counts: BTreeMap<String, i64> = BTreeMap::new();
        match &self.inner.db {
            None => self.jobs().jobs.values().for_each(|j| *counts.entry(name(&j.status, j.available_at > now)).or_default() += 1),
            Some(db) => {
                let rows = or_say(db.query("SELECT status, available_at > ? AS later, COUNT(*) AS n FROM _lyn_jobs GROUP BY 1, 2", &[SqlValue::Int(now as i64)]));
                for r in &rows {
                    let int = |k: &str| r.get(k).and_then(SqlValue::as_i64).unwrap_or(0);
                    *counts.entry(name(r.get("status").and_then(SqlValue::as_str).unwrap_or(""), int("later") == 1)).or_default() += int("n");
                }
            }
        }
        let mut out = Json::from_pairs(["pending", "delayed", "reserved", "failed", "completed"].map(|k| (k, Json::Int(counts.get(k).copied().unwrap_or(0)))));
        out.insert("queues", Json::from_pairs(self.unfinished()));
        out
    }

    /// How many jobs each queue has that wait or run.
    fn unfinished(&self) -> Vec<(String, Json)> {
        let mut n: BTreeMap<String, i64> = BTreeMap::new();
        match &self.inner.db {
            None => self.jobs().jobs.values().filter(|j| matches!(j.status.as_str(), "pending" | "reserved")).for_each(|j| *n.entry(j.queue.clone()).or_default() += 1),
            Some(db) => {
                for r in or_say(db.query("SELECT queue, COUNT(*) AS n FROM _lyn_jobs WHERE status IN ('pending', 'reserved') GROUP BY queue", &[])) {
                    n.insert(r.get("queue").and_then(SqlValue::as_str).unwrap_or("").to_string(), r.get("n").and_then(SqlValue::as_i64).unwrap_or(0));
                }
            }
        }
        n.into_iter().map(|(k, v)| (k, Json::Int(v))).collect()
    }

    /// The jobs that wait or run, the next one first.
    pub fn waiting(&self, limit: usize) -> Vec<JobRecord> {
        match &self.inner.db {
            None => {
                let mut all: Vec<JobRecord> = self.jobs().jobs.values().filter(|j| matches!(j.status.as_str(), "pending" | "reserved")).cloned().collect();
                all.sort_by_key(|j| (-(j.priority as i64), j.available_at, j.id));
                all.truncate(limit);
                all
            }
            Some(db) => or_say(Self::select(db, "WHERE status IN ('pending', 'reserved') ORDER BY priority DESC, available_at, id LIMIT ?", &[SqlValue::Int(limit as i64)])),
        }
    }

    /// The jobs that changed last, for their progress.
    pub fn latest_progress(&self, limit: usize) -> Vec<JobRecord> {
        match &self.inner.db {
            None => {
                let mut all: Vec<JobRecord> = self.jobs().jobs.values().filter(|j| j.attempts > 0).cloned().collect();
                all.sort_by_key(|j| std::cmp::Reverse((j.updated_at, j.id)));
                all.truncate(limit);
                all
            }
            Some(db) => or_say(Self::select(db, "WHERE attempts > 0 ORDER BY updated_at DESC, id DESC LIMIT ?", &[SqlValue::Int(limit as i64)])),
        }
    }
}

#[cfg(all(test, feature = "sqlite"))]
mod tests {
    use super::*;

    #[test]
    fn queue_dedup_progress_owner_guard_and_dead_letter_retry() {
        let db = Connection::open_memory().unwrap();
        let q = Queue::with_sqlite(db).unwrap();
        q.register("export_csv", |ctx, payload| {
            ctx.progress(50, "Generating rows...", None);
            let n = payload.get("rows").and_then(Json::as_i64).unwrap_or(0);
            Ok(Json::Int(n * 2))
        });

        let opts = DispatchOptions {
            unique_key: Some("csv:1".into()),
            owner_id: Some("alice".into()),
            ..Default::default()
        };
        let mut p = Json::object();
        p.insert("rows", Json::Int(10));
        let id1 = q.dispatch("export_csv", p.clone(), opts.clone()).unwrap();
        let id2 = q.dispatch("export_csv", p, opts).unwrap();
        assert_eq!(id1, id2); // unique_key dedup

        // Job guard only allows owner (H-19)
        let guard = q.job_guard();
        let mut req_alice = Request::new("GET", "/_lyn/live");
        req_alice.user_id = Some("alice".into());
        let mut req_bob = Request::new("GET", "/_lyn/live");
        req_bob.user_id = Some("bob".into());
        assert!(guard(&req_alice, &format!("job.{}", id1)));
        assert!(!guard(&req_bob, &format!("job.{}", id1)));

        assert_eq!(q.work("default", 5), 1);
        let prog = q.job_progress(id1).unwrap();
        assert_eq!(prog.get("progress").and_then(Json::as_i64), Some(100));
        assert_eq!(prog.get("result").and_then(Json::as_i64), Some(20));
    }

    /// Two processes with one database: they see the same jobs, and each job is run by one of them.
    #[test]
    fn workers_share_the_jobs_of_a_database() {
        let dir = crate::temp::Temp::new("lyn_queue");
        let file = dir.join("jobs.db");
        let open = || Queue::with_sqlite(Connection::open_sqlite(&file.to_string_lossy(), true).unwrap()).unwrap();
        let (app, worker) = (open(), open());
        let ran = Arc::new(Mutex::new(Vec::new()));
        for q in [&app, &worker] {
            let ran = ran.clone();
            q.register("count", move |ctx, _| {
                ran.lock().held().push(ctx.job_id);
                Ok(Json::Null)
            });
        }
        for _ in 0..40 {
            app.dispatch("count", Json::Null, Default::default()).unwrap();
        }
        let (a, b) = std::thread::scope(|s| {
            let a = s.spawn(|| app.work("default", 100));
            let b = s.spawn(|| worker.work("default", 100));
            (a.join().unwrap(), b.join().unwrap())
        });
        let mut ids = ran.lock().held().clone();
        ids.sort();
        assert_eq!((a + b, ids), (40, (1..=40).collect()));
        assert_eq!(app.stats_json()["completed"].as_i64(), Some(40));
    }

    /// A database of an earlier version gets the columns that came later, and Studio's lists work in both kinds.
    #[test]
    fn what_studio_lists() {
        let db = Connection::open_memory().unwrap();
        db.exec("CREATE TABLE _lyn_jobs (id INTEGER PRIMARY KEY AUTOINCREMENT, queue TEXT NOT NULL DEFAULT 'default', name TEXT NOT NULL, payload TEXT NOT NULL, owner_id TEXT, unique_key TEXT, priority INTEGER NOT NULL DEFAULT 0, status TEXT NOT NULL DEFAULT 'pending', attempts INTEGER NOT NULL DEFAULT 0, max_attempts INTEGER NOT NULL DEFAULT 3, available_at INTEGER NOT NULL DEFAULT 0, reserved_until INTEGER NOT NULL DEFAULT 0, progress_pct INTEGER NOT NULL DEFAULT 0, progress_msg TEXT NOT NULL DEFAULT '', result TEXT, last_error TEXT)").unwrap();
        for q in [Queue::memory(), Queue::with_sqlite(db).unwrap()] {
            q.register("ok", |ctx, _| {
                assert!(ctx.queue.find(ctx.job_id).is_some_and(|j| j.reserved_by.is_some() && j.reserved_at > 0));
                Ok(Json::Null)
            });
            let on = |queue: &str, priority: i32| DispatchOptions { queue: queue.into(), priority, ..Default::default() };
            q.dispatch("ok", Json::Null, on("mail", 0)).unwrap();
            let first = q.dispatch("ok", Json::Null, on("mail", 5)).unwrap();
            q.dispatch("ok", Json::Null, on("other", 1)).unwrap();
            let waiting = q.waiting(2);
            assert_eq!((waiting.len(), waiting[0].id, waiting[0].created_at > 0), (2, first, true));
            assert_eq!(q.stats_json()["queues"].to_json_string(), r#"{"mail":2,"other":1}"#);
            assert!(q.latest_progress(9).is_empty());
            assert_eq!(q.work("mail", 1), 1);
            assert_eq!(q.latest_progress(9).iter().map(|j| (j.id, j.status.clone())).collect::<Vec<_>>(), [(first, "completed".to_string())]);
        }
    }

    #[test]
    fn a_panic_is_a_failed_attempt_and_attempts_end() {
        for q in [Queue::memory(), Queue::with_sqlite(Connection::open_memory().unwrap()).unwrap()] {
            q.register("bad", |_, _| panic!("no paper"));
            let once = || DispatchOptions { max_attempts: 1, ..Default::default() };
            let id = q.dispatch("bad", Json::Null, once()).unwrap();
            assert_eq!(q.work("default", 5), 1);
            let j = q.find(id).unwrap();
            assert_eq!((j.status.as_str(), j.last_error.as_deref()), ("failed", Some("It panicked: no paper")));
            // A worker that went away: the attempt counts, and there is one more when there may be
            for (max, then) in [(1, "failed"), (2, "reserved")] {
                let id = q.dispatch("bad", Json::Null, DispatchOptions { max_attempts: max, queue: "gone".into(), ..Default::default() }).unwrap();
                assert_eq!(q.claim_next("gone").unwrap().id, id);
                assert!(q.claim_next("gone").is_none(), "it is another's");
                match &q.inner.db {
                    None => q.jobs().jobs.get_mut(&id).unwrap().reserved_until = 1,
                    Some(db) => { db.execute("UPDATE _lyn_jobs SET reserved_until = 1 WHERE id = ?", &[SqlValue::Int(id)]).unwrap(); }
                }
                let next = q.claim_next("gone");
                assert_eq!((next.is_some(), q.find(id).unwrap().status.as_str()), (then == "reserved", then));
                // The first worker comes back: the job isn't its any more
                if let Some(now) = next {
                    q.finish(&JobRecord { attempts: 1, ..now.clone() }, Ok(Json::Null), None);
                    assert_eq!(q.find(id).unwrap().status, "reserved");
                    q.renew(&now);
                    assert!(q.claim_next("gone").is_none());
                    q.finish(&now, Ok(Json::Int(1)), None);
                    assert_eq!(q.find(id).unwrap().status, "completed");
                }
            }
        }
    }

    /// The database is away when a job ends: it is waited for, and the job isn't done twice.
    #[test]
    fn a_database_that_is_away_when_a_job_ends() {
        let db = Connection::open_memory().unwrap();
        let q = Queue::with_sqlite(db.clone()).unwrap();
        let (away, times) = (db.clone(), Arc::new(Mutex::new(0)));
        let n = times.clone();
        q.register("pay", move |_, _| {
            *n.lock().held() += 1;
            away.exec("ALTER TABLE _lyn_jobs RENAME TO away")?;
            let db = away.clone();
            std::thread::spawn(move || {
                std::thread::sleep(Duration::from_millis(500));
                db.exec("ALTER TABLE away RENAME TO _lyn_jobs").unwrap();
            });
            Ok(Json::Int(7))
        });
        let id = q.dispatch("pay", Json::Null, Default::default()).unwrap();
        assert_eq!((q.work("default", 9), *times.lock().held()), (1, 1));
        let j = q.find(id).unwrap();
        assert_eq!((j.status.as_str(), j.result), ("completed", Some(Json::Int(7))));
    }

    /// It is away for longer than the worker waits: how the job went is written down when it is back, and it isn't done twice.
    #[test]
    fn a_database_that_is_away_for_long() {
        let dir = crate::temp::Temp::new("lyn queue away");
        let file = dir.join("app.sqlite");
        let db = Connection::open_sqlite(file.to_str().unwrap(), true).unwrap();
        let q = Queue::with_sqlite(db.clone()).unwrap();
        let (away, times) = (db.clone(), Arc::new(Mutex::new(0)));
        let n = times.clone();
        q.register("pay", move |_, _| {
            *n.lock().held() += 1;
            away.exec("ALTER TABLE _lyn_jobs RENAME TO away")?;
            Ok(Json::Int(7))
        });
        let pay = |times: u32| q.dispatch("pay", Json::Null, DispatchOptions { max_attempts: times, ..Default::default() }).unwrap();
        let back = "ALTER TABLE away RENAME TO _lyn_jobs; UPDATE _lyn_jobs SET reserved_until = 0 WHERE status = 'reserved'";
        // (its time as this worker's is over when the database is back)
        let first = pay(3);
        assert_eq!((q.work("default", 9), *times.lock().held(), q.write_notes()), (1, 1, false));
        db.exec(back).unwrap();
        assert_eq!((q.work("default", 9), *times.lock().held()), (0, 1), "it is done");
        let job = |id| q.find(id).map(|j| (j.status, j.attempts, j.result, j.last_error)).unwrap();
        assert_eq!(job(first), ("completed".into(), 1, Some(Json::Int(7)), None));
        // Another worker found it without an answer, on its last attempt
        let second = pay(1);
        q.work("default", 9);
        db.exec(back).unwrap();
        let other = Queue::with_sqlite(Connection::open_sqlite(file.to_str().unwrap(), true).unwrap()).unwrap();
        other.dispatch("else", Json::Null, Default::default()).unwrap();
        other.work("default", 1);
        assert_eq!(job(second).0, "failed");
        assert!(q.write_notes());
        assert_eq!(job(second), ("completed".into(), 1, Some(Json::Int(7)), None));
        // Another worker has it: how it goes there counts. And a database that refuses the note only
        let third = pay(3);
        q.work("default", 1);
        q.work("default", 1);
        assert_eq!(*times.lock().held(), 3);
        db.exec(back).unwrap();
        db.exec("UPDATE _lyn_jobs SET attempts = 2, reserved_until = 9999999999 WHERE status = 'reserved'").unwrap();
        assert!(q.write_notes());
        assert_eq!((job(third).0.as_str(), job(third).1), ("reserved", 2));
        db.exec("DELETE FROM _lyn_jobs; CREATE TRIGGER no BEFORE UPDATE OF status ON _lyn_jobs WHEN NEW.status = 'completed' BEGIN SELECT RAISE(ABORT, 'no'); END").unwrap();
        q.register("tea", |_, _| Ok(Json::Null));
        let tea = q.dispatch("tea", Json::Null, Default::default()).unwrap();
        assert_eq!(q.work("default", 9), 1);
        db.exec("UPDATE _lyn_jobs SET reserved_until = 0").unwrap();
        assert_eq!((q.work("default", 9), job(tea).1), (0, 1), "it isn't done again");
    }

    /// A payload that can't be read is no payload of `null`: the job fails, once, and those behind it are done.
    #[test]
    fn a_payload_that_cant_be_read() {
        let db = Connection::open_memory().unwrap();
        let q = Queue::with_sqlite(db.clone()).unwrap();
        let ran = Arc::new(Mutex::new(Vec::new()));
        let r = ran.clone();
        q.register("pay", move |_, p| {
            r.lock().held().push(p.to_json_string());
            Ok(Json::Null)
        });
        let ids: Vec<i64> = (0..4).map(|n| q.dispatch("pay", Json::Int(n), Default::default()).unwrap()).collect();
        db.exec("UPDATE _lyn_jobs SET payload = '{\"amount\": 1' WHERE id = 1; UPDATE _lyn_jobs SET payload = x'00ff' WHERE id = 2; UPDATE _lyn_jobs SET payload = 'null' WHERE id = 3").unwrap();
        assert_eq!(q.work("default", 9), 4);
        assert_eq!(*ran.lock().held(), ["null", "3"]);
        for id in &ids[..2] {
            let j = q.find(*id).unwrap();
            assert!((j.status.as_str(), j.attempts, j.progress_msg.as_str()) == ("failed", 1, FAILED) && j.last_error.unwrap().starts_with("What the job was given can't be read: "));
        }
        assert_eq!(q.failed().len(), 2);
    }

    /// Whoever follows a job reads that it failed. Why is for the developer, unless the job says it to visitors.
    #[test]
    fn what_pages_read_of_a_job_that_failed() {
        let db = Connection::open_memory().unwrap();
        for q in [Queue::memory(), Queue::with_sqlite(db.clone()).unwrap()] {
            q.register("bad", |ctx, p| match p.as_str() {
                Some("told") => Err(ctx.for_visitors("The file has no rows")),
                Some("other") => {
                    ctx.for_visitors("The file has no rows");
                    Err("no such table: secrets".into())
                }
                _ => panic!("no answer from redis://app:pw@cache.test"),
            });
            for (what, max, message) in [("told", 1, "The file has no rows"), ("other", 1, FAILED), ("panic", 1, FAILED), ("told", 2, AGAIN), ("panic", 2, AGAIN)] {
                let id = q.dispatch("bad", Json::from(what), DispatchOptions { max_attempts: max, ..Default::default() }).unwrap();
                q.work("default", 1);
                let p = q.job_progress(id).unwrap();
                assert_eq!((p["message"].as_str(), p["error"].as_str()), (Some(message), Some(message)), "{what}");
                let reason = q.find(id).unwrap().last_error.unwrap();
                assert!(if what == "panic" { reason.contains("cache.test") } else { !reason.is_empty() }, "{reason}");
            }
        }
        // What 0.4.1 wrote
        let q = Queue::with_sqlite(db.clone()).unwrap();
        db.exec("DELETE FROM _lyn_jobs; INSERT INTO _lyn_jobs (id, name, payload, status, progress_msg, last_error) VALUES (1, 'a', '1', 'failed', 'Failed: /srv/x', '/srv/x'), (2, 'a', '1', 'pending', 'Retrying after error: /srv/x', '/srv/x'), (3, 'a', '1', 'pending', 'Failed: by hand', NULL)").unwrap();
        assert_eq!([1, 2, 3].map(|id| q.job_progress(id).unwrap()["message"].as_str().unwrap().to_string()), [FAILED, AGAIN, "Failed: by hand"]);
        assert!(!q.job_progress(1).unwrap().to_json_string().contains("/srv/x"));
    }

    /// The wait before the next attempt doubles, up to 256 seconds: a job with many attempts isn't put off for years.
    #[test]
    fn the_wait_before_another_attempt() {
        let q = Queue::memory();
        let id = q.dispatch("bad", Json::Null, DispatchOptions { max_attempts: 40, ..Default::default() }).unwrap();
        for (attempt, wait) in [(1, 2), (3, 8), (8, 256), (9, 256), (39, 256)] {
            let now = now_unix();
            let mut j = q.find(id).unwrap();
            (j.status, j.attempts) = ("reserved".into(), attempt);
            q.jobs().jobs.insert(id, j.clone());
            q.finish(&j, Err("no".into()), None);
            let at = q.find(id).unwrap().available_at - now;
            assert!((wait..=wait + 2).contains(&at), "{attempt}: {at}");
        }
    }

    /// A job for later waits, and one for "never" isn't due at once.
    #[test]
    fn jobs_for_later() {
        for q in [Queue::memory(), Queue::with_sqlite(Connection::open_memory().unwrap()).unwrap()] {
            q.register("ok", |_, _| Ok(Json::Null));
            for delay_secs in [3600, u64::MAX, 0] {
                q.dispatch("ok", Json::Null, DispatchOptions { delay_secs, ..Default::default() }).unwrap();
            }
            assert_eq!((q.work("default", 9), q.waiting(9).len()), (1, 2));
            assert_eq!(q.waiting(9).iter().map(|j| j.available_at).max(), Some(i64::MAX as u64));
        }
    }
}
