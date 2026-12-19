//! Scheduled Cron Task Runner: 5-field `CronExpression` evaluator + fluent `Scheduler`
//! (`every_minute`, `hourly`, `daily`, `daily_at`, `weekly`, `weekdays`, `cron`, `no_overlap` lock).

use std::collections::BTreeSet;
use std::sync::{Arc, Mutex};

use crate::db::Connection;

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct CronTime {
    pub minute: u32,  // 0..=59
    pub hour: u32,    // 0..=23
    pub day: u32,     // 1..=31
    pub month: u32,   // 1..=12
    pub weekday: u32, // 0..=6 (0 = Sunday)
}

#[derive(Debug, Clone)]
pub struct CronExpression {
    pub raw: String,
    minutes: BTreeSet<u32>,
    hours: BTreeSet<u32>,
    days: BTreeSet<u32>,
    months: BTreeSet<u32>,
    weekdays: BTreeSet<u32>,
}

impl CronExpression {
    pub fn parse(expr: &str) -> Result<Self, String> {
        let parts: Vec<&str> = expr.split_whitespace().collect();
        if parts.len() != 5 {
            return Err(format!("Cron expression '{}' must have exactly 5 fields", expr));
        }
        Ok(Self {
            raw: expr.to_string(),
            minutes: parse_field(parts[0], 0, 59)?,
            hours: parse_field(parts[1], 0, 23)?,
            days: parse_field(parts[2], 1, 31)?,
            months: parse_field(&numbered(parts[3], MONTHS, 1), 1, 12)?,
            weekdays: parse_field(&numbered(parts[4], DAYS, 0), 0, 7)?
                .into_iter()
                .map(|w| if w == 7 { 0 } else { w })
                .collect(),
        })
    }

    pub fn matches(&self, t: &CronTime) -> bool {
        self.minutes.contains(&t.minute)
            && self.hours.contains(&t.hour)
            && self.days.contains(&t.day)
            && self.months.contains(&t.month)
            && self.weekdays.contains(&(t.weekday % 7))
    }
}

const MONTHS: &[&str] = &["jan", "feb", "mar", "apr", "may", "jun", "jul", "aug", "sep", "oct", "nov", "dec"];
const DAYS: &[&str] = &["sun", "mon", "tue", "wed", "thu", "fri", "sat"];

/// `MON-FRI` as `1-5`.
fn numbered(spec: &str, names: &[&str], first: usize) -> String {
    let spec = spec.to_ascii_lowercase();
    names.iter().enumerate().fold(spec, |s, (i, n)| s.replace(n, &(i + first).to_string()))
}

fn parse_field(spec: &str, min: u32, max: u32) -> Result<BTreeSet<u32>, String> {
    let mut out = BTreeSet::new();
    for item in spec.split(',') {
        let (base, step) = match item.split_once('/') {
            Some((b, s)) => {
                let st: u32 = s.parse().map_err(|_| format!("Invalid cron step '{}'", s))?;
                if st == 0 {
                    return Err("Cron step cannot be 0".to_string());
                }
                (b, st)
            }
            None => (item, 1),
        };
        let (start, end) = if base == "*" {
            (min, max)
        } else if let Some((a, b)) = base.split_once('-') {
            let lo: u32 = a.parse().map_err(|_| format!("Invalid cron range '{}'", base))?;
            let hi: u32 = b.parse().map_err(|_| format!("Invalid cron range '{}'", base))?;
            if lo < min || hi > max || lo > hi {
                return Err(format!("Cron range '{}' out of bounds {}..={}", base, min, max));
            }
            (lo, hi)
        } else {
            let v: u32 = base.parse().map_err(|_| format!("Invalid cron value '{}'", base))?;
            if v < min || v > max {
                return Err(format!("Cron value {} out of bounds {}..={}", v, min, max));
            }
            if step > 1 {
                (v, max)
            } else {
                (v, v)
            }
        };
        let mut cur = start;
        while cur <= end {
            out.insert(cur);
            cur += step;
        }
    }
    Ok(out)
}

pub type TaskFn = Arc<dyn Fn() -> Result<(), String> + Send + Sync>;

#[derive(Clone)]
pub struct ScheduledTask {
    pub name: String,
    pub expression: CronExpression,
    pub no_overlap: bool,
    pub running: Arc<Mutex<bool>>,
    pub action: TaskFn,
}

#[derive(Clone, Default)]
pub struct Scheduler {
    tasks: Arc<Mutex<Vec<ScheduledTask>>>,
    db: Arc<Mutex<Option<Connection>>>,
}

/// How long a task is taken for running after its process was last heard of, in seconds. While it runs, it says so every
/// third of that.
const LEASE: i64 = 90;

/// A task that this process runs, in the table `_lyn_locks` that all processes of the app see.
struct Lease {
    db: Connection,
    name: String,
    owner: String,
    /// Ends the thread that renews it
    stop: Option<(std::sync::mpsc::Sender<()>, std::thread::JoinHandle<()>)>,
}

impl Lease {
    /// `None` when another process runs the task, or ran it for this minute already.
    fn take(db: &Connection, name: &str, minute: &str) -> Result<Option<Lease>, String> {
        db.exec("CREATE TABLE IF NOT EXISTS _lyn_locks (name TEXT PRIMARY KEY, owner TEXT NOT NULL, until INTEGER NOT NULL, ran TEXT NOT NULL)")?;
        let owner = crate::crypto::random_hex(16).map_err(|e| e.to_string())?;
        let now = crate::http::middleware::now_unix() as i64;
        // (one statement: of two processes at the same moment, one changes the row)
        let (got, _) = db.execute(
            "INSERT INTO _lyn_locks (name, owner, until, ran) VALUES (?, ?, ?, ?) ON CONFLICT (name) DO UPDATE SET owner = excluded.owner, until = excluded.until, ran = excluded.ran WHERE until <= ? AND (ran <> excluded.ran OR until <= ?)",
            // (the minute has no year: a task for New Year's Day ran in "the same minute" a year ago)
            &[name.into(), owner.as_str().into(), (now + LEASE).into(), minute.into(), now.into(), (now - 86_400).into()],
        )?;
        if got == 0 {
            return Ok(None);
        }
        let mut lease = Lease { db: db.clone(), name: name.into(), owner, stop: None };
        let (db, name, owner) = (db.clone(), lease.name.clone(), lease.owner.clone());
        let (tx, rx) = std::sync::mpsc::channel::<()>();
        let renew = std::thread::spawn(move || {
            while let Err(std::sync::mpsc::RecvTimeoutError::Timeout) = rx.recv_timeout(std::time::Duration::from_secs(LEASE as u64 / 3)) {
                let until = crate::http::middleware::now_unix() as i64 + LEASE;
                let _ = db.execute("UPDATE _lyn_locks SET until = ? WHERE name = ? AND owner = ?", &[until.into(), name.as_str().into(), owner.as_str().into()]);
            }
        });
        lease.stop = Some((tx, renew));
        Ok(Some(lease))
    }
}

impl Drop for Lease {
    fn drop(&mut self) {
        if let Some((tx, renew)) = self.stop.take() {
            drop(tx);
            let _ = renew.join();
        }
        let _ = self.db.execute("UPDATE _lyn_locks SET until = ? WHERE name = ? AND owner = ?", &[(crate::http::middleware::now_unix() as i64).into(), self.name.as_str().into(), self.owner.as_str().into()]);
    }
}

impl Scheduler {
    pub fn new() -> Self {
        Self::default()
    }

    /// Keeps tasks with `no_overlap` from running twice at a time across processes, on one computer or several that share
    /// this database: `schedule:run` each minute from cron, or `schedule:work` on two servers. Each then runs at most once
    /// for a minute. An app that has `s.open_db()` has this.
    pub fn use_database(&self, db: &Connection) {
        *self.db.lock().unwrap() = Some(db.clone());
    }

    pub fn call(
        &self,
        name: impl Into<String>,
        cron_expr: &str,
        no_overlap: bool,
        action: impl Fn() -> Result<(), String> + Send + Sync + 'static,
    ) -> Result<(), String> {
        let expression = CronExpression::parse(cron_expr)?;
        self.tasks.lock().unwrap().push(ScheduledTask {
            name: name.into(),
            expression,
            no_overlap,
            running: Arc::new(Mutex::new(false)),
            action: Arc::new(action),
        });
        Ok(())
    }

    pub fn every_minute(&self, name: &str, action: impl Fn() -> Result<(), String> + Send + Sync + 'static) {
        let _ = self.call(name, "* * * * *", true, action);
    }

    pub fn hourly(&self, name: &str, action: impl Fn() -> Result<(), String> + Send + Sync + 'static) {
        let _ = self.call(name, "0 * * * *", true, action);
    }

    pub fn daily_at(&self, name: &str, hour: u32, minute: u32, action: impl Fn() -> Result<(), String> + Send + Sync + 'static) {
        let _ = self.call(name, &format!("{} {} * * *", minute, hour), true, action);
    }

    pub fn weekdays(&self, name: &str, hour: u32, minute: u32, action: impl Fn() -> Result<(), String> + Send + Sync + 'static) {
        let _ = self.call(name, &format!("{} {} * * 1-5", minute, hour), true, action);
    }

    pub fn list(&self) -> Vec<(String, String, bool)> {
        self.tasks
            .lock()
            .unwrap()
            .iter()
            .map(|t| (t.name.clone(), t.expression.raw.clone(), t.no_overlap))
            .collect()
    }

    pub fn run_due(&self, now: &CronTime) -> Vec<(String, Result<(), String>)> {
        let snapshot = self.tasks.lock().unwrap().clone();
        let mut results = Vec::new();
        for task in snapshot {
            if !task.expression.matches(now) {
                continue;
            }
            if task.no_overlap {
                let mut r = task.running.lock().unwrap();
                if *r {
                    continue;
                }
                *r = true;
            }
            let db = self.db.lock().unwrap().clone().filter(|_| task.no_overlap);
            let minute = format!("{:02}-{:02} {:02}:{:02}", now.month, now.day, now.hour, now.minute);
            // `None`: another process has it
            let lease = match db.map(|db| Lease::take(&db, &task.name, &minute)) {
                None => Some(Ok(None)),
                Some(Ok(None)) => None,
                Some(Ok(Some(l))) => Some(Ok(Some(l))),
                Some(Err(e)) => Some(Err(format!("it didn't run, as the table of running tasks can't be read: {}", e))),
            };
            let res = lease.map(|l| l.and_then(|_lease| std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| (task.action)())).unwrap_or_else(|_| Err("it panicked".into()))));
            if task.no_overlap {
                *task.running.lock().unwrap() = false;
            }
            if let Some(res) = res {
                results.push((task.name, res));
            }
        }
        results
    }
}

/// Converts a UNIX timestamp (UTC) into a `CronTime`.
pub fn unix_to_cron_time(secs: u64) -> CronTime {
    let days_since_epoch = (secs / 86400) as i64;
    let rem = secs % 86400;
    let hour = (rem / 3600) as u32;
    let minute = ((rem % 3600) / 60) as u32;
    let weekday = ((days_since_epoch + 4).rem_euclid(7)) as u32; // 1970-01-01 was Thursday (4)

    // Civil date from days since 1970-01-01 (Howard Hinnant algorithm)
    let z = days_since_epoch + 719_468;
    let era = if z >= 0 { z } else { z - 146_096 } / 146_097;
    let doe = (z - era * 146_097) as u32;
    let yoe = (doe - doe / 1460 + doe / 36524 - doe / 146_096) / 365;
    let doy = doe - (365 * yoe + yoe / 4 - yoe / 100);
    let mp = (5 * doy + 2) / 153;
    let day = doy - (153 * mp + 2) / 5 + 1;
    let month = if mp < 10 { mp + 3 } else { mp - 9 };

    CronTime {
        minute,
        hour,
        day,
        month,
        weekday,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn cron_expression_and_scheduler_work() {
        let expr = CronExpression::parse("*/15 9-17 * * 1-5").unwrap();
        assert!(expr.matches(&CronTime { minute: 30, hour: 10, day: 17, month: 12, weekday: 4 }));
        assert!(!expr.matches(&CronTime { minute: 31, hour: 10, day: 17, month: 12, weekday: 4 }));
        assert!(!expr.matches(&CronTime { minute: 30, hour: 10, day: 17, month: 12, weekday: 0 }));

        let sched = Scheduler::new();
        sched.every_minute("digest", || Ok(()));
        let out = sched.run_due(&CronTime { minute: 0, hour: 12, day: 1, month: 1, weekday: 1 });
        assert_eq!(out.len(), 1);
        assert!(out[0].1.is_ok());
    }

    #[test]
    fn months_and_days_have_names() {
        let at = |month, weekday| CronTime { minute: 0, hour: 9, day: 5, month, weekday };
        let e = CronExpression::parse("0 9 * JAN,jun-aug MON-FRI").unwrap();
        assert!(e.matches(&at(1, 1)) && e.matches(&at(7, 5)) && !e.matches(&at(2, 1)) && !e.matches(&at(7, 0)));
        assert!(CronExpression::parse("0 9 * * MONDAY").is_err() && CronExpression::parse("0 9 MON * *").is_err());
    }

    /// Two processes are two schedulers with a connection each to one file.
    #[cfg(feature = "sqlite")]
    #[test]
    fn a_task_runs_in_one_process_at_a_time() {
        let file = std::env::temp_dir().join(format!("lyn_locks_{}.db", crate::crypto::random_hex(8).unwrap()));
        let path = file.to_string_lossy().into_owned();
        let count = Arc::new(Mutex::new(0));
        let (started, wait) = std::sync::mpsc::channel();
        let process = |hold: Option<std::sync::mpsc::Receiver<()>>| {
            let s = Scheduler::new();
            s.use_database(&Connection::open_sqlite(&path, true).unwrap());
            let (count, started, hold) = (count.clone(), started.clone(), Mutex::new(hold));
            s.every_minute("digest", move || {
                *count.lock().unwrap() += 1;
                if let Some(h) = hold.lock().unwrap().take() {
                    started.send(()).unwrap();
                    h.recv().unwrap();
                }
                Ok(())
            });
            s
        };
        let at = |minute| CronTime { minute, hour: 12, day: 1, month: 1, weekday: 1 };
        let (go_on, hold) = std::sync::mpsc::channel();
        let (a, b) = (process(Some(hold)), process(None));
        let long = std::thread::spawn(move || a.run_due(&at(0)).len());
        wait.recv().unwrap();
        // While it runs in one, the other leaves it: in this minute, and the next
        assert_eq!((b.run_due(&at(0)).len(), b.run_due(&at(1)).len()), (0, 0));
        go_on.send(()).unwrap();
        assert_eq!(long.join().unwrap(), 1);
        // Done for this minute, so only the next one is due
        assert_eq!((b.run_due(&at(0)).len(), b.run_due(&at(2)).len(), *count.lock().unwrap()), (0, 1, 2));

        // A process that died while it ran one doesn't keep it forever
        let db = Connection::open_sqlite(&path, true).unwrap();
        let until = |secs: i64| db.execute("UPDATE _lyn_locks SET owner = 'gone', until = ?", &[(crate::http::middleware::now_unix() as i64 + secs).into()]).unwrap();
        until(30);
        assert_eq!(b.run_due(&at(3)).len(), 0);
        until(-1);
        assert_eq!((b.run_due(&at(3)).len(), b.run_due(&at(3)).len()), (1, 0));
        until(-90_000); // (the same minute of another year)
        assert_eq!(b.run_due(&at(3)).len(), 1);
        for end in ["", "-wal", "-shm"] {
            let _ = std::fs::remove_file(format!("{}{}", path, end));
        }
    }
}
