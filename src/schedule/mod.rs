//! Scheduled Cron Task Runner: 5-field `CronExpression` evaluator + fluent `Scheduler`
//! (`every_minute`, `hourly`, `daily`, `daily_at`, `weekly`, `weekdays`, `cron`, `no_overlap` lock).

use std::collections::BTreeSet;
use std::fs::File;
use std::sync::{Arc, Mutex};

use crate::db::Connection;
use crate::dev::activity::{keeping, task_keys, ActivityStore, Run};
use crate::sync::Held;

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct CronTime {
    pub minute: u32,  // 0..=59
    pub hour: u32,    // 0..=23
    pub day: u32,     // 1..=31
    pub month: u32,   // 1..=12
    pub weekday: u32, // 0..=6 (0 = Sunday)
}

#[derive(Default, Debug, Clone)]
pub struct CronExpression {
    pub raw: String,
    minutes: BTreeSet<u32>,
    hours: BTreeSet<u32>,
    days: BTreeSet<u32>,
    months: BTreeSet<u32>,
    weekdays: BTreeSet<u32>,
    /// Why it can't be read. It matches no minute then
    pub(crate) problem: Option<String>,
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
            problem: None,
        })
    }

    pub fn matches(&self, t: &CronTime) -> bool {
        self.minutes.contains(&t.minute)
            && self.hours.contains(&t.hour)
            && self.days.contains(&t.day)
            && self.months.contains(&t.month)
            && self.weekdays.contains(&(t.weekday % 7))
    }

    /// The next minute after `now` that it matches, in Unix seconds (UTC). None when there is none within four years (29 February).
    pub fn next_run(&self, now: u64) -> Option<u64> {
        let mut at = now.checked_sub(now % 60)?.checked_add(60)?;
        let last = at.checked_add(4 * 366 * 86_400)?;
        while at < last {
            let t = unix_to_cron_time(at);
            if self.matches(&t) {
                return Some(at);
            }
            // (with the hour and minute that it has: only a day that can't match is skipped)
            let of_day = self.minutes.first().zip(self.hours.first()).is_some_and(|(m, h)| self.matches(&CronTime { minute: *m, hour: *h, ..t }));
            at += if of_day { 60 } else { 86_400 - at % 86_400 };
        }
        None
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
            let Some(next) = cur.checked_add(step) else { break };
            cur = next;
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
    /// `None` when another process runs the task, or ran it for this minute already. Without a minute it only asks for the
    /// first of the two, and isn't that minute's run.
    fn take(db: &Connection, name: &str, minute: Option<&str>, owner: &str) -> Result<Option<Lease>, String> {
        db.exec("CREATE TABLE IF NOT EXISTS _lyn_locks (name TEXT PRIMARY KEY, owner TEXT NOT NULL, until INTEGER NOT NULL, ran TEXT NOT NULL)")?;
        let now = crate::http::middleware::now_unix() as i64;
        let (until, a_day_ago) = (now + LEASE, now - 86_400);
        // (one statement: of two processes at the same moment, one changes the row. The minute has no year: a task for New
        // Year's Day ran in "the same minute" a year ago)
        let (got, _) = match minute {
            Some(minute) => db.execute(
                "INSERT INTO _lyn_locks (name, owner, until, ran) VALUES (?, ?, ?, ?) ON CONFLICT (name) DO UPDATE SET owner = excluded.owner, until = excluded.until, ran = excluded.ran WHERE until <= ? AND (ran <> excluded.ran OR until <= ?)",
                &[name.into(), owner.into(), until.into(), minute.into(), now.into(), a_day_ago.into()],
            ),
            None => db.execute(
                "INSERT INTO _lyn_locks (name, owner, until, ran) VALUES (?, ?, ?, '') ON CONFLICT (name) DO UPDATE SET owner = excluded.owner, until = excluded.until, ran = CASE WHEN until <= ? THEN '' ELSE ran END WHERE until <= ?",
                &[name.into(), owner.into(), until.into(), a_day_ago.into(), now.into()],
            ),
        }?;
        if got == 0 {
            return Ok(None);
        }
        let mut lease = Lease { db: db.clone(), name: name.into(), owner: owner.into(), stop: None };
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

/// Gives back the row of a run, and only its own.
fn give_back(db: &Connection, name: &str, owner: &str) {
    let now = crate::http::middleware::now_unix() as i64;
    if let Err(e) = db.execute("UPDATE _lyn_locks SET until = ? WHERE name = ? AND owner = ? AND until > ?", &[now.into(), name.into(), owner.into(), now.into()]) {
        eprintln!("[lyn] the task {} can't run again for {} seconds: {}", name, LEASE, e);
    }
}

impl Drop for Lease {
    fn drop(&mut self) {
        if let Some((tx, renew)) = self.stop.take() {
            drop(tx);
            let _ = renew.join();
        }
        give_back(&self.db, &self.name, &self.owner);
    }
}

/// A task with `no_overlap` that this process runs.
struct Busy(Arc<Mutex<bool>>);

impl Busy {
    fn take(running: &Arc<Mutex<bool>>) -> Option<Self> {
        (!std::mem::replace(&mut *running.lock().held(), true)).then(|| Self(running.clone()))
    }
}

impl Drop for Busy {
    fn drop(&mut self) {
        *self.0.lock().held() = false;
    }
}

/// How a run of a task ended.
pub(crate) struct Ended {
    pub result: Result<(), String>,
    /// None when it never began
    pub ms: Option<f64>,
}

/// What the lock of a task is called: its name, and which one of that name it is from the second on.
fn lock_name(all: &[ScheduledTask], i: usize) -> String {
    match all[..i].iter().filter(|t| t.name == all[i].name).count() {
        0 => all[i].name.clone(),
        n => format!("{}\n{}", all[i].name, n + 1),
    }
}

pub(crate) fn panic_text(e: &(dyn std::any::Any + Send)) -> String {
    e.downcast_ref::<String>().cloned().or_else(|| e.downcast_ref::<&str>().map(|s| s.to_string())).unwrap_or_default()
}

impl Scheduler {
    pub fn new() -> Self {
        Self::default()
    }

    /// Keeps tasks with `no_overlap` from running twice at a time across processes, on one computer or several that share
    /// this database: `schedule:run` each minute from cron, or `schedule:work` on two servers. Each then runs at most once
    /// for a minute. An app that has `s.open_db()` has this.
    pub fn use_database(&self, db: &Connection) {
        *self.db.lock().held() = Some(db.clone());
    }

    /// Adds a task for the times of a cron expression. One that can't be read doesn't keep the app from starting: its task is
    /// there, never runs, and fails with the reason whenever the scheduler looks, while the others run. So there is no error
    /// here, only a result for the `?` behind it.
    pub fn call(
        &self,
        name: impl Into<String>,
        cron_expr: &str,
        no_overlap: bool,
        action: impl Fn() -> Result<(), String> + Send + Sync + 'static,
    ) -> Result<(), String> {
        self.at(&name.into(), cron_expr, no_overlap, Arc::new(action));
        Ok(())
    }

    fn at(&self, name: &str, expr: &str, no_overlap: bool, action: TaskFn) {
        let expression = CronExpression::parse(expr).unwrap_or_else(|e| CronExpression { raw: expr.into(), problem: Some(e), ..Default::default() });
        self.tasks.lock().held().push(ScheduledTask { name: name.into(), expression, no_overlap, running: Default::default(), action });
    }

    pub fn every_minute(&self, name: &str, action: impl Fn() -> Result<(), String> + Send + Sync + 'static) {
        self.at(name, "* * * * *", true, Arc::new(action));
    }

    pub fn hourly(&self, name: &str, action: impl Fn() -> Result<(), String> + Send + Sync + 'static) {
        self.at(name, "0 * * * *", true, Arc::new(action));
    }

    pub fn daily_at(&self, name: &str, hour: u32, minute: u32, action: impl Fn() -> Result<(), String> + Send + Sync + 'static) {
        self.at(name, &format!("{minute} {hour} * * *"), true, Arc::new(action));
    }

    pub fn weekdays(&self, name: &str, hour: u32, minute: u32, action: impl Fn() -> Result<(), String> + Send + Sync + 'static) {
        self.at(name, &format!("{minute} {hour} * * 1-5"), true, Arc::new(action));
    }

    pub fn list(&self) -> Vec<(String, String, bool)> {
        self.tasks
            .lock()
            .held()
            .iter()
            .map(|t| (t.name.clone(), t.expression.raw.clone(), t.no_overlap))
            .collect()
    }

    /// The tasks as they were registered.
    pub(crate) fn tasks(&self) -> Vec<ScheduledTask> {
        self.tasks.lock().held().clone()
    }

    /// The tasks whose time can't be read, for the log of a server that starts.
    pub(crate) fn never_run(&self) -> Vec<String> {
        self.tasks().into_iter().filter_map(|t| Some(format!("the task {} never runs: {}", t.name, t.expression.problem?))).collect()
    }

    /// Runs the task at a position now, whether or not it is due: `None` when it is running already. `owner` marks its lock,
    /// so that it can be given back for this run when its process is gone (`forget`). `hold` is a lock that the caller has for
    /// this run.
    pub(crate) fn run_now(&self, i: usize, owner: &str, hold: Option<File>) -> Option<Ended> {
        self.run(&self.tasks(), i, None, owner, hold, keeping())
    }

    /// Gives back what a run took whose process ended before it could.
    pub(crate) fn forget(&self, i: usize, owner: &str) {
        let (all, db) = (self.tasks(), self.db.lock().held().clone());
        if let (Some(db), true) = (db, all.get(i).is_some_and(|t| t.no_overlap)) {
            give_back(&db, &lock_name(&all, i), owner);
        }
    }

    /// `store`: where it is kept for Studio. That changes nothing here, as all of it is silent.
    fn run(&self, all: &[ScheduledTask], i: usize, minute: Option<&str>, owner: &str, hold: Option<File>, store: Option<ActivityStore>) -> Option<Ended> {
        let task = &all[i];
        let busy = if task.no_overlap { Some(Busy::take(&task.running)?) } else { None };
        let db = self.db.lock().held().clone();
        let keys = task_keys(all.iter().map(|t| t.name.as_str()));
        let started = || store.as_ref().and_then(|s| s.run_started(&keys[i]));
        // (its locks are given back first: whoever sees that it has ended can run it again at once)
        let ended = |run: Option<Run>, (lease, busy, hold): (Option<Lease>, Option<Busy>, Option<File>), e: &Ended| {
            drop((lease, busy));
            hold.map(crate::dev::lock::give_back);
            if let (Some(s), Some(run)) = (&store, run) {
                s.run_ended(run, e.ms, e.result.as_ref().err().map(String::as_str), &keys);
            }
        };
        if let (Some(why), Some(_)) = (&task.expression.problem, minute) {
            let e = Ended { result: Err(format!("it didn't run: {why}")), ms: None };
            ended(started(), (None, busy, hold), &e);
            return Some(e);
        }
        let lease = match db.as_ref().filter(|_| task.no_overlap).map(|db| Lease::take(db, &lock_name(all, i), minute, owner)) {
            None => None,
            Some(Ok(None)) => return None, // another process has it
            Some(Ok(lease)) => lease,
            Some(Err(e)) => {
                let e = Ended { result: Err(format!("it didn't run, as the table of running tasks can't be read: {}", e)), ms: None };
                ended(started(), (None, busy, hold), &e);
                return Some(e);
            }
        };
        let (run, at) = (started(), std::time::Instant::now());
        let was_free = db.as_ref().is_some_and(|db| !db.is_left_open());
        let result = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| (task.action)()))
            .unwrap_or_else(|e| Err(Some(panic_text(&*e)).filter(|m| !m.is_empty()).map_or_else(|| "it panicked".into(), |m| format!("it panicked: {}", m))));
        let e = Ended { result, ms: Some(at.elapsed().as_secs_f64() * 1000.0) };
        if let Some(db) = db.filter(|db| was_free && db.is_left_open()) {
            let _ = db.exec("ROLLBACK"); // (a `BEGIN` of its own, which would keep everything else out)
        }
        ended(run, (lease, busy, hold), &e);
        Some(e)
    }

    pub fn run_due(&self, now: &CronTime) -> Vec<(String, Result<(), String>)> {
        let all = self.tasks();
        let minute = format!("{:02}-{:02} {:02}:{:02}", now.month, now.day, now.hour, now.minute);
        let mut results = Vec::new();
        for (i, task) in all.iter().enumerate().filter(|(_, t)| t.expression.problem.is_some() || t.expression.matches(now)) {
            let ended = match crate::crypto::random_hex(16) {
                Ok(owner) => self.run(&all, i, Some(&minute), &owner, None, keeping()),
                Err(e) => Some(Ended { result: Err(e.to_string()), ms: None }),
            };
            results.extend(ended.map(|e| (task.name.clone(), e.result)));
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

    /// What can't be a time is an error that says what is wrong, not a task that never runs.
    #[test]
    fn expressions_that_are_none() {
        for (wrong, why) in [
            ("5-2 * * * *", "Cron range '5-2' out of bounds 0..=59"), ("* 22-3 * * *", "Cron range '22-3'"), ("0-60 * * * *", "Cron range '0-60'"), ("* * 0-5 * *", "Cron range '0-5'"), ("* * * 12-1 *", "Cron range '12-1'"),
            ("a-5 * * * *", "Invalid cron range 'a-5'"), ("5- * * * *", "Invalid cron range '5-'"), ("*/0 * * * *", "Cron step cannot be 0"), ("*/x * * * *", "Invalid cron step 'x'"), ("60 * * * *", "Cron value 60"), ("-1 * * * *", "Invalid cron range '-1'"),
        ] {
            let e = CronExpression::parse(wrong).err().unwrap_or_else(|| panic!("{wrong} is taken"));
            assert!(e.contains(why), "{wrong}: {e}");
        }
        assert!(CronExpression::parse("5-5 2-5 1-31/7 * *").is_ok());
    }

    #[test]
    fn the_next_minute_that_matches() {
        // 2027-01-01 00:00:30, a Friday
        let now = 1_798_761_630;
        let next = |e: &str| CronExpression::parse(e).unwrap().next_run(now).map(|n| (n as i64 - (now as i64 - 30)) / 60);
        assert_eq!(next("* * * * *"), Some(1));
        assert_eq!(next("0 0 * * *"), Some(1440), "not the minute that is going on");
        assert_eq!(next("30 3 * * *"), Some(210));
        assert_eq!(next("0 9 * * MON"), Some(3 * 1440 + 540));
        assert_eq!(next("0 0 29 2 *"), Some(424 * 1440), "29 February 2028");
        assert_eq!(next("0 0 31 2 *"), None);
        let e = CronExpression::parse("59 23 31 12 *").unwrap();
        assert_eq!(e.next_run(now).map(unix_to_cron_time), Some(CronTime { minute: 59, hour: 23, day: 31, month: 12, weekday: 5 }));
        assert_eq!(e.next_run(u64::MAX), None);
        // A step that is as large as a number can be
        assert_eq!(CronExpression::parse("5/4294967295 * * * *").unwrap().next_run(now).map(|n| unix_to_cron_time(n).minute), Some(5));
    }

    #[test]
    fn a_task_that_fails_leaves_the_others() {
        let s = Scheduler::new();
        s.every_minute("panics", || panic!("boom {}", 7));
        s.every_minute("odd", || std::panic::panic_any(7));
        s.every_minute("fails", || Err("no".into()));
        let twice = Arc::new(Mutex::new(0));
        for _ in 0..2 {
            let n = twice.clone();
            s.every_minute("same name", move || {
                *n.lock().unwrap() += 1;
                Ok(())
            });
        }
        #[cfg(feature = "sqlite")]
        s.use_database(&Connection::open_memory().unwrap());
        let at = CronTime { minute: 0, hour: 12, day: 1, month: 1, weekday: 1 };
        let got: Vec<_> = s.run_due(&at).into_iter().map(|r| r.1.err()).collect();
        assert_eq!(got, [Some("it panicked: boom 7".into()), Some("it panicked".into()), Some("no".into()), None, None]);
        assert_eq!(*twice.lock().unwrap(), 2, "each of two with one name");
        // None is taken for running after that
        assert!((0..5).all(|i| s.run_now(i, "me", None).is_some()));
    }

    /// Whoever writes 24 for midnight learns it from the scheduler, and the app starts and its other tasks run.
    #[test]
    fn a_time_that_is_none() {
        let s = Scheduler::new();
        let ran = Arc::new(Mutex::new(0));
        for hour in [24, 3] {
            let n = ran.clone();
            s.daily_at("report", hour, 0, move || {
                *n.lock().unwrap() += 1;
                Ok(())
            });
        }
        s.weekdays("digest", 6, 60, || Ok(()));
        for (name, when, no_overlap) in [("sync", "every day", false), ("tidy", "", true)] {
            assert_eq!(s.call(name, when, no_overlap, || Ok(())), Ok(()), "{when}");
        }
        assert_eq!(s.list().iter().map(|t| (t.1.as_str(), t.2)).collect::<Vec<_>>(), [("0 24 * * *", true), ("0 3 * * *", true), ("60 6 * * 1-5", true), ("every day", false), ("", true)]);
        let fields = |e: &str| format!("Cron expression '{e}' must have exactly 5 fields");
        assert_eq!(s.never_run(), [
            "the task report never runs: Cron value 24 out of bounds 0..=23".to_string(), "the task digest never runs: Cron value 60 out of bounds 0..=59".into(),
            format!("the task sync never runs: {}", fields("every day")), format!("the task tidy never runs: {}", fields("")),
        ]);
        #[cfg(feature = "sqlite")]
        s.use_database(&Connection::open_memory().unwrap());
        let failed = |name: &str, why: &str| (name.to_string(), Err(format!("it didn't run: {why}")));
        let (midnight, digest) = (failed("report", "Cron value 24 out of bounds 0..=23"), failed("digest", "Cron value 60 out of bounds 0..=59"));
        let (sync, tidy) = (failed("sync", &fields("every day")), failed("tidy", &fields("")));
        assert_eq!(s.run_due(&CronTime { minute: 0, hour: 3, day: 1, month: 1, weekday: 1 }), [midnight.clone(), ("report".into(), Ok(())), digest.clone(), sync.clone(), tidy.clone()]);
        assert_eq!(s.run_due(&CronTime { minute: 0, hour: 0, day: 1, month: 1, weekday: 1 }), [midnight, digest, sync, tidy]);
        assert_eq!((*ran.lock().unwrap(), s.tasks()[0].expression.next_run(1_798_761_630)), (1, None));
        assert!(s.run_now(0, "me", None).is_some_and(|e| e.result.is_ok()) && *ran.lock().unwrap() == 2, "Run now doesn't ask for the time");
    }

    #[cfg(feature = "sqlite")]
    #[test]
    fn run_now_is_not_the_run_of_a_minute() {
        let db = Connection::open_memory().unwrap();
        let s = Scheduler::new();
        s.use_database(&db);
        s.every_minute("digest", || Ok(()));
        let other = db.clone();
        s.every_minute("leaves one open", move || other.exec("BEGIN; CREATE TABLE left (id INTEGER)"));
        let at = |minute| CronTime { minute, hour: 12, day: 1, month: 1, weekday: 1 };
        let due = |m| s.run_due(&at(m)).iter().filter(|r| r.0 == "digest").count();
        assert!(s.run_now(0, "a", None).is_some());
        assert_eq!((due(0), due(0)), (1, 0), "Run now before it doesn't count, and once it ran it isn't due again");
        assert!(s.run_now(0, "b", None).is_some_and(|e| e.result.is_ok()), "Run now in that minute");
        assert_eq!((due(0), due(1)), (0, 1), "nor does it make the minute forgotten");
        assert!(!db.is_left_open() && !db.list_tables().unwrap().contains(&"left".to_string()), "its transaction was rolled back");

        // Of a run whose process is gone, only its own lock is given back
        let until = |owner: &str| db.execute("UPDATE _lyn_locks SET owner = ?, until = ? WHERE name = 'digest'", &[owner.into(), (crate::http::middleware::now_unix() as i64 + 60).into()]).unwrap();
        until("gone");
        assert!(s.run_now(0, "c", None).is_none());
        s.forget(0, "another");
        assert!(s.run_now(0, "c", None).is_none());
        s.forget(0, "gone");
        assert!(s.run_now(0, "c", None).is_some());
        s.forget(9, "gone");

        // The same minute of another year, with a Run now in between
        db.execute("UPDATE _lyn_locks SET until = until - 100000", &[]).unwrap();
        assert!(s.run_now(0, "d", None).is_some());
        assert_eq!(due(1), 1);

        // The table can't be read: that task failed, and says so
        db.exec("DROP TABLE _lyn_locks; CREATE VIEW _lyn_locks AS SELECT 1 AS name").unwrap();
        let e = s.run_now(0, "e", None).unwrap();
        assert!(e.ms.is_none() && e.result.unwrap_err().starts_with("it didn't run, as the table of running tasks can't be read"));
    }

    /// Whoever sees that a run has ended can run the task again at once: its locks are given back before that is noted.
    #[cfg(all(feature = "sqlite", unix))]
    #[test]
    fn locks_are_given_back_before_the_end_shows() {
        use crate::dev::lock;
        use std::sync::atomic::{AtomicUsize, Ordering::SeqCst};
        let dir = crate::temp::Temp::new("lyn ended é");
        let store = ActivityStore::new(dir.clone());
        let s = Scheduler::new();
        s.use_database(&Connection::open_memory().unwrap());
        let times = Arc::new(AtomicUsize::new(0));
        let n = times.clone();
        s.every_minute("digest", move || {
            n.fetch_add(1, SeqCst);
            Ok(())
        });
        let all = s.tasks();
        let key = &task_keys(["digest"].into_iter())[0];
        let running = || store.runs().get(key).is_some_and(|r| r.running);
        // Somebody holds the list of last runs, so an end takes a tenth of a second to be noted. In that time the task is free
        store.runs_folder().unwrap();
        let list = lock::lock_file(&dir.join("studio/schedule.lock")).unwrap();
        assert!(lock::alone(&list));
        let its = dir.join("its.lock");
        let seen = (0..20).any(|_| {
            let (before, hold) = (times.load(SeqCst), lock::lock_file(&its).unwrap());
            assert!(lock::alone(&hold));
            std::thread::scope(|scope| {
                let first = scope.spawn(|| s.run(&all, 0, None, "a", Some(hold), Some(store.clone())));
                while times.load(SeqCst) == before {
                    std::thread::yield_now();
                }
                loop {
                    let shows = running();
                    let free = lock::alone(&lock::lock_file(&its).unwrap()) && s.run(&all, 0, None, "b", None, None).is_some();
                    assert!(shows || free, "it has ended, and can't run");
                    if free || !shows {
                        assert!(first.join().unwrap().is_some_and(|e| e.result.is_ok()));
                        return shows;
                    }
                }
            })
        });
        assert!(seen, "its end was noted first, each time");
        assert!(!running());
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
        let dir = crate::temp::Temp::new("lyn_locks");
        let path = dir.join("app.db").to_string_lossy().into_owned();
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
    }

    /// A task that takes the table of locks away itself (it cleans up too much) ran all the same, and runs again.
    #[cfg(feature = "sqlite")]
    #[test]
    fn a_task_that_takes_its_own_lock_away() {
        let db = Connection::open_memory().unwrap();
        let s = Scheduler::new();
        s.use_database(&db);
        let d = db.clone();
        s.call("clean up", "* * * * *", true, move || d.exec("DROP TABLE _lyn_locks")).unwrap();
        for minute in 0..2 {
            assert_eq!(s.run_due(&CronTime { minute, hour: 12, day: 1, month: 1, weekday: 1 }), [("clean up".to_string(), Ok(()))]);
        }
    }
}
