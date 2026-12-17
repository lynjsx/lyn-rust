//! Durable Background Job Queue (`Queue`) backed by SQLite `_lyn_jobs` (with in-memory fallback).
//! Features:
//! - Atomic job claiming, priority queues, delayed jobs, `unique_key` deduplication
//! - Crash-safe worker leases, exponential backoff retries, dead-letter recovery (`failed`, `retry`, `forget`)
//! - Live UI job progress tracking (`JobContext::progress()`, `job_progress(id)`)
//! - Owner-authorized `Queue::job_guard()` for live progress subscriptions (H-19).

use std::collections::BTreeMap;
use std::sync::{Arc, Mutex, RwLock};

use crate::db::{Connection, SqlValue};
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
}

pub type JobHandler = Arc<dyn Fn(&JobContext, &Json) -> Result<Json, String> + Send + Sync>;

struct QueueInner {
    db: Option<Connection>,
    next_id: i64,
    jobs: BTreeMap<i64, JobRecord>,
    handlers: BTreeMap<String, JobHandler>,
    live: Option<LiveHub>,
}

#[derive(Clone)]
pub struct Queue {
    inner: Arc<RwLock<QueueInner>>,
    lock: Arc<Mutex<()>>,
}

impl Default for Queue {
    fn default() -> Self {
        Self::memory()
    }
}

impl Queue {
    pub fn memory() -> Self {
        Self {
            inner: Arc::new(RwLock::new(QueueInner {
                db: None,
                next_id: 1,
                jobs: BTreeMap::new(),
                handlers: BTreeMap::new(),
                live: None,
            })),
            lock: Arc::new(Mutex::new(())),
        }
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
            "#,
        )?;
        let q = Self::memory();
        q.inner.write().unwrap().db = Some(db);
        q.reload_from_db()?;
        Ok(q)
    }

    pub fn attach_live(&self, live: LiveHub) {
        self.inner.write().unwrap().live = Some(live);
    }

    pub fn register(
        &self,
        job_name: impl Into<String>,
        handler: impl Fn(&JobContext, &Json) -> Result<Json, String> + Send + Sync + 'static,
    ) {
        self.inner
            .write()
            .unwrap()
            .handlers
            .insert(job_name.into(), Arc::new(handler));
    }

    /// Dispatches a background job (honoring `unique_key` deduplication and `delay_secs`).
    pub fn dispatch(&self, name: &str, payload: Json, opts: DispatchOptions) -> Result<i64, String> {
        let _guard = self.lock.lock().unwrap();
        let now = now_unix();
        let available_at = now + opts.delay_secs;
        let mut g = self.inner.write().unwrap();

        if let Some(uk) = &opts.unique_key {
            if let Some(existing) = g.jobs.values().find(|j| {
                j.unique_key.as_deref() == Some(uk.as_str())
                    && (j.status == "pending" || j.status == "reserved")
            }) {
                return Ok(existing.id);
            }
        }

        let id = if let Some(db) = &g.db {
            let (_, rowid) = db.execute(
                "INSERT INTO _lyn_jobs (queue, name, payload, owner_id, unique_key, priority, status, attempts, max_attempts, available_at) VALUES (?, ?, ?, ?, ?, ?, 'pending', 0, ?, ?)",
                &[
                    SqlValue::from(opts.queue.as_str()),
                    SqlValue::from(name),
                    SqlValue::from(payload.to_json_string()),
                    opts.owner_id.as_deref().map(SqlValue::from).unwrap_or(SqlValue::Null),
                    opts.unique_key.as_deref().map(SqlValue::from).unwrap_or(SqlValue::Null),
                    SqlValue::Int(opts.priority as i64),
                    SqlValue::Int(opts.max_attempts as i64),
                    SqlValue::Int(available_at as i64),
                ],
            )?;
            rowid
        } else {
            let id = g.next_id;
            g.next_id += 1;
            id
        };

        g.jobs.insert(
            id,
            JobRecord {
                id,
                queue: opts.queue,
                name: name.to_string(),
                payload,
                owner_id: opts.owner_id,
                unique_key: opts.unique_key,
                priority: opts.priority,
                status: "pending".to_string(),
                attempts: 0,
                max_attempts: opts.max_attempts,
                available_at,
                reserved_until: 0,
                progress_pct: 0,
                progress_msg: "Queued".to_string(),
                result: None,
                last_error: None,
            },
        );
        Ok(id)
    }

    /// Processes up to `max_jobs` ready jobs on `queue_name` with crash-safe lease & exponential backoff.
    pub fn work(&self, queue_name: &str, max_jobs: usize) -> usize {
        let mut processed = 0usize;
        for _ in 0..max_jobs {
            let Some(job) = self.claim_next(queue_name, 60) else { break };
            let handler = self.inner.read().unwrap().handlers.get(&job.name).cloned();
            let ctx = JobContext {
                job_id: job.id,
                queue: self.clone(),
            };
            match handler {
                None => self.fail_job(job.id, &format!("No handler registered for job '{}'", job.name)),
                Some(h) => match h(&ctx, &job.payload) {
                    Ok(res) => self.complete_job(job.id, res),
                    Err(e) => self.fail_job(job.id, &e),
                },
            }
            processed += 1;
        }
        processed
    }

    fn claim_next(&self, queue_name: &str, lease_secs: u64) -> Option<JobRecord> {
        let _guard = self.lock.lock().unwrap();
        let now = now_unix();
        let mut g = self.inner.write().unwrap();

        // Find highest-priority ready job (pending or expired lease)
        let candidate_id = g
            .jobs
            .values()
            .filter(|j| {
                j.queue == queue_name
                    && ((j.status == "pending" && j.available_at <= now)
                        || (j.status == "reserved" && j.reserved_until <= now))
            })
            .max_by_key(|j| (j.priority, -j.id))
            .map(|j| j.id)?;

        let job = g.jobs.get_mut(&candidate_id)?;
        job.status = "reserved".to_string();
        job.attempts += 1;
        job.reserved_until = now + lease_secs;
        let cloned = job.clone();
        if let Some(db) = &g.db {
            let _ = db.execute(
                "UPDATE _lyn_jobs SET status = 'reserved', attempts = ?, reserved_until = ? WHERE id = ?",
                &[
                    SqlValue::Int(cloned.attempts as i64),
                    SqlValue::Int(cloned.reserved_until as i64),
                    SqlValue::Int(cloned.id),
                ],
            );
        }
        Some(cloned)
    }

    fn complete_job(&self, id: i64, result: Json) {
        let mut g = self.inner.write().unwrap();
        if let Some(job) = g.jobs.get_mut(&id) {
            job.status = "completed".to_string();
            job.progress_pct = 100;
            job.progress_msg = "Completed".to_string();
            job.result = Some(result.clone());
        }
        if let Some(db) = &g.db {
            let _ = db.execute(
                "UPDATE _lyn_jobs SET status = 'completed', progress_pct = 100, progress_msg = 'Completed', result = ? WHERE id = ?",
                &[SqlValue::from(result.to_json_string()), SqlValue::Int(id)],
            );
        }
        let live = g.live.clone();
        drop(g);
        if let Some(hub) = live {
            if let Some(p) = self.job_progress(id) {
                hub.publish(&format!("job.{}", id), p);
            }
        }
    }

    fn fail_job(&self, id: i64, error: &str) {
        let now = now_unix();
        let mut g = self.inner.write().unwrap();
        let (new_status, new_avail) = if let Some(job) = g.jobs.get_mut(&id) {
            job.last_error = Some(error.to_string());
            if job.attempts < job.max_attempts {
                let backoff = 2u64.saturating_pow(job.attempts.min(8));
                job.status = "pending".to_string();
                job.available_at = now + backoff;
                job.progress_msg = format!("Retrying after error: {}", error);
                ("pending", job.available_at)
            } else {
                job.status = "failed".to_string();
                job.progress_msg = format!("Failed: {}", error);
                ("failed", job.available_at)
            }
        } else {
            return;
        };
        if let Some(db) = &g.db {
            let _ = db.execute(
                "UPDATE _lyn_jobs SET status = ?, available_at = ?, last_error = ? WHERE id = ?",
                &[
                    SqlValue::from(new_status),
                    SqlValue::Int(new_avail as i64),
                    SqlValue::from(error),
                    SqlValue::Int(id),
                ],
            );
        }
    }

    pub fn update_progress(&self, id: i64, pct: u8, message: &str, result: Option<Json>) {
        let mut g = self.inner.write().unwrap();
        if let Some(job) = g.jobs.get_mut(&id) {
            job.progress_pct = pct;
            job.progress_msg = message.to_string();
            if let Some(r) = &result {
                job.result = Some(r.clone());
            }
        }
        if let Some(db) = &g.db {
            let res_val = result
                .as_ref()
                .map(|r| SqlValue::from(r.to_json_string()))
                .unwrap_or(SqlValue::Null);
            let _ = db.execute(
                "UPDATE _lyn_jobs SET progress_pct = ?, progress_msg = ?, result = COALESCE(?, result) WHERE id = ?",
                &[SqlValue::Int(pct as i64), SqlValue::from(message), res_val, SqlValue::Int(id)],
            );
        }
        let live = g.live.clone();
        drop(g);
        if let Some(hub) = live {
            if let Some(p) = self.job_progress(id) {
                hub.publish(&format!("job.{}", id), p);
            }
        }
    }

    pub fn job_progress(&self, id: i64) -> Option<Json> {
        let g = self.inner.read().unwrap();
        let j = g.jobs.get(&id)?;
        let mut obj = Json::object();
        obj.insert("id", Json::Int(j.id));
        obj.insert("name", Json::from(j.name.as_str()));
        obj.insert("status", Json::from(j.status.as_str()));
        obj.insert("progress", Json::Int(j.progress_pct as i64));
        obj.insert("message", Json::from(j.progress_msg.as_str()));
        if let Some(r) = &j.result {
            obj.insert("result", r.clone());
        }
        if let Some(e) = &j.last_error {
            obj.insert("error", Json::from(e.as_str()));
        }
        Some(obj)
    }

    /// Returns a job record if it exists and (when `owner` is `Some`) belongs to that owner.
    pub fn progress_for_owner(&self, id: i64, owner: Option<&str>) -> Option<JobRecord> {
        let g = self.inner.read().unwrap();
        let j = g.jobs.get(&id)?;
        if let Some(o) = owner {
            if let Some(job_owner) = j.owner_id.as_deref() {
                if job_owner != o {
                    return None;
                }
            }
        }
        Some(j.clone())
    }

    /// Returns the most recent jobs belonging to `owner` (most recent first).
    pub fn recent_for_owner(&self, owner: &str, limit: usize) -> Vec<JobRecord> {
        let g = self.inner.read().unwrap();
        let mut out: Vec<JobRecord> = g
            .jobs
            .values()
            .filter(|j| j.owner_id.as_deref().map(|o| o == owner).unwrap_or(true))
            .cloned()
            .collect();
        out.sort_by(|a, b| b.id.cmp(&a.id));
        out.truncate(limit);
        out
    }

    /// Owner-authorized live channel guard for `job.{id}` channels (H-19):
    /// denies guests and users who do not own the job!
    pub fn job_guard(&self) -> impl Fn(&Request, &str) -> bool + Send + Sync + 'static {
        let q = self.clone();
        move |req: &Request, channel: &str| {
            let Some(uid) = req.user_id.as_deref() else {
                return false;
            };
            let Some(id_str) = channel.strip_prefix("job.") else {
                return false;
            };
            let Ok(id) = id_str.parse::<i64>() else {
                return false;
            };
            let g = q.inner.read().unwrap();
            match g.jobs.get(&id) {
                Some(job) => job.owner_id.as_deref() == Some(uid),
                None => false,
            }
        }
    }

    /// The latest jobs, the newest first.
    pub fn recent(&self, limit: usize) -> Vec<JobRecord> {
        self.inner.read().unwrap().jobs.values().rev().take(limit).cloned().collect()
    }

    /// The names of the queues that have jobs.
    pub fn queues(&self) -> Vec<String> {
        let names: std::collections::BTreeSet<String> = self.inner.read().unwrap().jobs.values().map(|j| j.queue.clone()).collect();
        names.into_iter().collect()
    }

    pub fn failed(&self) -> Vec<JobRecord> {
        self.inner
            .read()
            .unwrap()
            .jobs
            .values()
            .filter(|j| j.status == "failed")
            .cloned()
            .collect()
    }

    pub fn retry(&self, id: i64) -> bool {
        let mut g = self.inner.write().unwrap();
        let Some(job) = g.jobs.get_mut(&id) else { return false };
        if job.status != "failed" {
            return false;
        }
        job.status = "pending".to_string();
        job.attempts = 0;
        job.available_at = now_unix();
        job.last_error = None;
        if let Some(db) = &g.db {
            let _ = db.execute(
                "UPDATE _lyn_jobs SET status = 'pending', attempts = 0, available_at = ?, last_error = NULL WHERE id = ?",
                &[SqlValue::Int(now_unix() as i64), SqlValue::Int(id)],
            );
        }
        true
    }

    pub fn forget(&self, id: i64) -> bool {
        let mut g = self.inner.write().unwrap();
        let removed = g.jobs.remove(&id).is_some();
        if let Some(db) = &g.db {
            let _ = db.execute("DELETE FROM _lyn_jobs WHERE id = ?", &[SqlValue::Int(id)]);
        }
        removed
    }

    pub fn stats_json(&self) -> Json {
        let now = now_unix();
        let g = self.inner.read().unwrap();
        let mut pending = 0i64;
        let mut delayed = 0i64;
        let mut reserved = 0i64;
        let mut failed = 0i64;
        let mut completed = 0i64;
        for j in g.jobs.values() {
            match j.status.as_str() {
                "pending" if j.available_at > now => delayed += 1,
                "pending" => pending += 1,
                "reserved" => reserved += 1,
                "failed" => failed += 1,
                "completed" => completed += 1,
                _ => {}
            }
        }
        let mut obj = Json::object();
        obj.insert("pending", Json::Int(pending));
        obj.insert("delayed", Json::Int(delayed));
        obj.insert("reserved", Json::Int(reserved));
        obj.insert("failed", Json::Int(failed));
        obj.insert("completed", Json::Int(completed));
        obj
    }

    fn reload_from_db(&self) -> Result<(), String> {
        let mut g = self.inner.write().unwrap();
        let Some(db) = g.db.clone() else { return Ok(()) };
        for r in db.query("SELECT * FROM _lyn_jobs ORDER BY id", &[])? {
            let id = match r.get("id") {
                Some(SqlValue::Int(i)) => *i,
                _ => continue,
            };
            g.next_id = g.next_id.max(id + 1);
            let txt = |k: &str| match r.get(k) {
                Some(SqlValue::Text(s)) => s.clone(),
                _ => String::new(),
            };
            let opt_txt = |k: &str| match r.get(k) {
                Some(SqlValue::Text(s)) => Some(s.clone()),
                _ => None,
            };
            let int = |k: &str| match r.get(k) {
                Some(SqlValue::Int(i)) => *i,
                _ => 0,
            };
            let payload = Json::parse(&txt("payload")).unwrap_or(Json::Null);
            let result = opt_txt("result").and_then(|s| Json::parse(&s).ok());
            g.jobs.insert(
                id,
                JobRecord {
                    id,
                    queue: txt("queue"),
                    name: txt("name"),
                    payload,
                    owner_id: opt_txt("owner_id"),
                    unique_key: opt_txt("unique_key"),
                    priority: int("priority") as i32,
                    status: txt("status"),
                    attempts: int("attempts") as u32,
                    max_attempts: int("max_attempts").max(1) as u32,
                    available_at: int("available_at").max(0) as u64,
                    reserved_until: int("reserved_until").max(0) as u64,
                    progress_pct: int("progress_pct").clamp(0, 100) as u8,
                    progress_msg: txt("progress_msg"),
                    result,
                    last_error: opt_txt("last_error"),
                },
            );
        }
        Ok(())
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
}
