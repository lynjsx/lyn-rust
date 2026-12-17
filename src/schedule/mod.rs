//! Scheduled Cron Task Runner: 5-field `CronExpression` evaluator + fluent `Scheduler`
//! (`every_minute`, `hourly`, `daily`, `daily_at`, `weekly`, `weekdays`, `cron`, `no_overlap` lock).

use std::collections::BTreeSet;
use std::sync::{Arc, Mutex};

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
            months: parse_field(parts[3], 1, 12)?,
            weekdays: parse_field(parts[4], 0, 7)?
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
}

impl Scheduler {
    pub fn new() -> Self {
        Self::default()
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
            let res = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| (task.action)())).unwrap_or_else(|_| Err("it panicked".into()));
            if task.no_overlap {
                *task.running.lock().unwrap() = false;
            }
            results.push((task.name, res));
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
}
