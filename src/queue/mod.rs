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
use std::time::Duration;

use crate::db::{Connection, Row, SqlValue};
use crate::http::middleware::now_unix;
use crate::http::request::Request;
use crate::json::Json;
use crate::live::LiveHub;

#[derive(Debug, Clone)]
pub struct JobRecord {
    pub id: i64,
    pub queue: String,
    pub name: String,
    pub payload: Json,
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
}

impl JobContext {
    pub fn progress(&self, pct: u8, message: &str, result: Option<Json>) {
        self.queue.update_progress(self.job_id, pct.min(100), message, result);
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
}

/// How long a job is its worker's. The worker takes it again before that, for as long as the job runs.
const LEASE_SECS: u64 = 60;
const RENEW_EVERY: Duration = Duration::from_secs(20);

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
    JobRecord {
        id: int("id"),
        queue: text("queue").unwrap_or_default(),
        name: text("name").unwrap_or_default(),
        payload: text("payload").and_then(|s| Json::parse(&s).ok()).unwrap_or(Json::Null),
        owner_id: text("owner_id"),
        unique_key: text("unique_key"),
        priority: int("priority") as i32,
        status: text("status").unwrap_or_default(),
        attempts: int("attempts") as u32,
        max_attempts: int("max_attempts").max(1) as u32,
        available_at: int("available_at").max(0) as u64,
        reserved_until: int("reserved_until").max(0) as u64,
        progress_pct: int("progress_pct").clamp(0, 100) as u8,
        progress_msg: text("progress_msg").unwrap_or_default(),
        result: text("result").and_then(|s| Json::parse(&s).ok()),
        last_error: text("last_error"),
    }
}

fn optional(v: Option<&str>) -> SqlValue {
    v.map_or(SqlValue::Null, SqlValue::from)
}

/// What a database said no to; the queue goes on.
fn or_say<T: Default>(r: Result<T, String>) -> T {
    r.unwrap_or_else(|e| {
        eprintln!("[lyn] the job queue: {}", e);
        T::default()
    })
}

const STOPPED: &str = "It stopped without an answer, as the app did";

impl Queue {
    fn of(db: Option<Connection>) -> Self {
        Self { inner: Arc::new(QueueInner { db, memory: Mutex::new(Memory { next_id: 1, ..Default::default() }), handlers: Default::default(), live: Default::default() }) }
    }

    pub fn memory() -> Self {
        Self::of(None)
    }

    pub fn with_sqlite(db: Connection) -> Result<Self, String> {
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
        Ok(Self::of(Some(db)))
    }

    pub fn attach_live(&self, live: LiveHub) {
        *self.inner.live.write().unwrap() = Some(live);
    }

    pub fn register(
        &self,
        job_name: impl Into<String>,
        handler: impl Fn(&JobContext, &Json) -> Result<Json, String> + Send + Sync + 'static,
    ) {
        self.inner.handlers.write().unwrap().insert(job_name.into(), Arc::new(handler));
    }

    fn jobs(&self) -> std::sync::MutexGuard<'_, Memory> {
        self.inner.memory.lock().unwrap_or_else(|e| e.into_inner())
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
            owner_id: opts.owner_id,
            unique_key: opts.unique_key,
            priority: opts.priority,
            status: "pending".to_string(),
            attempts: 0,
            max_attempts: opts.max_attempts.max(1),
            available_at: now_unix() + opts.delay_secs,
            reserved_until: 0,
            progress_pct: 0,
            progress_msg: "Queued".to_string(),
            result: None,
            last_error: None,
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
                "INSERT INTO _lyn_jobs (queue, name, payload, owner_id, unique_key, priority, max_attempts, available_at, progress_msg) VALUES (?, ?, ?, ?, ?, ?, ?, ?, 'Queued')",
                &[
                    job.queue.as_str().into(),
                    name.into(),
                    job.payload.to_json_string().into(),
                    optional(job.owner_id.as_deref()),
                    optional(job.unique_key.as_deref()),
                    SqlValue::Int(job.priority as i64),
                    SqlValue::Int(job.max_attempts as i64),
                    SqlValue::Int(job.available_at as i64),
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
            let Some(job) = &self.claim_next(queue_name) else { break };
            let handler = self.inner.handlers.read().unwrap().get(&job.name).cloned();
            let ctx = JobContext { job_id: job.id, queue: self.clone() };
            let result = match handler {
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
                        eprintln!("[lyn] job {} ({}) panicked: {}", job.id, job.name, why);
                        Err(format!("It panicked: {}", why))
                    })
                }),
            };
            self.finish(job, result);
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
            }
            let due = |j: &&mut JobRecord| j.queue == queue_name && ((j.status == "pending" && j.available_at <= now) || (j.status == "reserved" && j.reserved_until <= now));
            let job = m.jobs.values_mut().filter(due).max_by_key(|j| (j.priority, -j.id))?;
            job.status = "reserved".to_string();
            job.attempts += 1;
            job.reserved_until = now + LEASE_SECS;
            return Some(job.clone());
        };
        const DUE: &str = "WHERE queue = ? AND ((status = 'pending' AND available_at <= ?) OR (status = 'reserved' AND reserved_until <= ?)) ORDER BY priority DESC, id LIMIT 1";
        let due = [SqlValue::from(queue_name), SqlValue::Int(now as i64), SqlValue::Int(now as i64)];
        or_say(Self::select(db, DUE, &due)).first()?; // (looking is cheaper than a transaction)
        or_say(db.transaction(true, |db| {
            db.execute(
                "UPDATE _lyn_jobs SET status = 'failed', last_error = ? WHERE status = 'reserved' AND reserved_until <= ? AND attempts >= max_attempts",
                &[STOPPED.into(), SqlValue::Int(now as i64)],
            )?;
            let Some(mut job) = Self::select(db, DUE, &due)?.pop() else { return Ok(None) };
            job.status = "reserved".to_string();
            job.attempts += 1;
            job.reserved_until = now + LEASE_SECS;
            db.execute(
                "UPDATE _lyn_jobs SET status = 'reserved', attempts = ?, reserved_until = ? WHERE id = ?",
                &[SqlValue::Int(job.attempts as i64), SqlValue::Int(job.reserved_until as i64), SqlValue::Int(job.id)],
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

    /// Writes down how a job went, unless somebody else has it by now.
    fn finish(&self, job: &JobRecord, result: Result<Json, String>) {
        let mut j = job.clone();
        match result {
            Ok(r) => {
                (j.status, j.progress_pct, j.progress_msg) = ("completed".into(), 100, "Completed".into());
                (j.result, j.last_error) = (Some(r), None);
            }
            Err(e) if job.attempts < job.max_attempts => {
                j.status = "pending".into();
                j.available_at = now_unix() + 2u64.saturating_pow(job.attempts.min(8));
                j.progress_msg = format!("Retrying after error: {}", e);
                j.last_error = Some(e);
            }
            Err(e) => {
                j.status = "failed".into();
                j.progress_msg = format!("Failed: {}", e);
                j.last_error = Some(e);
            }
        }
        match &self.inner.db {
            None => {
                if let Some(m) = self.jobs().jobs.get_mut(&job.id).filter(|m| m.status == "reserved" && m.attempts == job.attempts) {
                    let failed = j.status != "completed";
                    *m = JobRecord { progress_pct: if failed { m.progress_pct } else { 100 }, result: if failed { m.result.clone() } else { j.result }, payload: m.payload.clone(), ..j };
                }
            }
            Some(db) => {
                let done = j.status == "completed";
                let result = j.result.as_ref().filter(|_| done).map(Json::to_json_string);
                or_say(db.execute(
                    "UPDATE _lyn_jobs SET status = ?, available_at = ?, progress_pct = CASE WHEN ? THEN 100 ELSE progress_pct END, progress_msg = ?, result = COALESCE(?, result), last_error = ? WHERE id = ? AND status = 'reserved' AND attempts = ?",
                    &[
                        j.status.as_str().into(),
                        SqlValue::Int(j.available_at as i64),
                        SqlValue::Int(done as i64),
                        j.progress_msg.as_str().into(),
                        optional(result.as_deref()),
                        optional(j.last_error.as_deref()),
                        SqlValue::Int(job.id),
                        SqlValue::Int(job.attempts as i64),
                    ],
                ));
            }
        }
        self.tell(job.id);
    }

    /// Tells the pages that follow the job.
    fn tell(&self, id: i64) {
        let live = self.inner.live.read().unwrap().clone();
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
                    job.result = result.or(job.result.take());
                }
            }
            Some(db) => {
                let result = result.map(|r| r.to_json_string());
                or_say(db.execute(
                    "UPDATE _lyn_jobs SET progress_pct = ?, progress_msg = ?, result = COALESCE(?, result) WHERE id = ?",
                    &[SqlValue::Int(pct as i64), message.into(), optional(result.as_deref()), SqlValue::Int(id)],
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
        obj.insert("message", Json::from(j.progress_msg));
        if let Some(r) = j.result {
            obj.insert("result", r);
        }
        if let Some(e) = j.last_error {
            obj.insert("error", Json::from(e));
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
                (job.status, job.attempts, job.available_at, job.last_error) = ("pending".into(), 0, now_unix(), None);
                true
            }
            Some(db) => {
                or_say(db.execute(
                    "UPDATE _lyn_jobs SET status = 'pending', attempts = 0, available_at = ?, last_error = NULL WHERE id = ? AND status = 'failed'",
                    &[SqlValue::Int(now_unix() as i64), SqlValue::Int(id)],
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
        Json::from_pairs(["pending", "delayed", "reserved", "failed", "completed"].map(|k| (k, Json::Int(counts.get(k).copied().unwrap_or(0)))))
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
        let file = std::env::temp_dir().join(format!("lyn_queue_{}.db", std::process::id()));
        let _ = std::fs::remove_file(&file);
        let open = || Queue::with_sqlite(Connection::open_sqlite(&file.to_string_lossy(), true).unwrap()).unwrap();
        let (app, worker) = (open(), open());
        let ran = Arc::new(Mutex::new(Vec::new()));
        for q in [&app, &worker] {
            let ran = ran.clone();
            q.register("count", move |ctx, _| {
                ran.lock().unwrap().push(ctx.job_id);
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
        let mut ids = ran.lock().unwrap().clone();
        ids.sort();
        assert_eq!((a + b, ids), (40, (1..=40).collect()));
        assert_eq!(app.stats_json()["completed"].as_i64(), Some(40));
        let _ = std::fs::remove_file(&file);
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
                    q.finish(&JobRecord { attempts: 1, ..now.clone() }, Ok(Json::Null));
                    assert_eq!(q.find(id).unwrap().status, "reserved");
                    q.renew(&now);
                    assert!(q.claim_next("gone").is_none());
                    q.finish(&now, Ok(Json::Int(1)));
                    assert_eq!(q.find(id).unwrap().status, "completed");
                }
            }
        }
    }
}
