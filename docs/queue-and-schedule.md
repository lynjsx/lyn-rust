# Jobs and Schedules

A job is work that the visitor doesn't wait for: an export, a batch of mail. A schedule starts work at set times. Both run in threads of the app that you start in the
[setup file](getting-started.md#the-setup-file); there is no separate worker program.

```rust
// setup.rs
use std::panic::{catch_unwind, AssertUnwindSafe};
use std::sync::OnceLock;
use std::time::Duration;
use lyn::db::Connection;
use lyn::queue::{JobContext, Queue};
use lyn::{Json, Setup};

static QUEUE: OnceLock<Queue> = OnceLock::new();

pub fn queue() -> &'static Queue {
    QUEUE.get().expect("setup() makes the queue")
}

/// Registers a job. A panic in it counts as an error.
fn job(q: &Queue, name: &str, run: impl Fn(&JobContext, &Json) -> Result<Json, String> + Send + Sync + 'static) {
    q.register(name, move |ctx, data| catch_unwind(AssertUnwindSafe(|| run(ctx, data))).unwrap_or_else(|_| Err("It panicked".into())));
}

fn export(ctx: &JobContext, data: &Json) -> Result<Json, String> {
    let year = data.get("year").and_then(Json::as_i64).ok_or("which year?")?;
    for part in 1..=4 {
        std::thread::sleep(Duration::from_millis(500)); // the work
        ctx.progress(part * 25, &format!("Part {part} of 4"), None);
        lyn::rt::publish("jobs");
    }
    Ok(Json::from(format!("/exports/{year}.csv")))
}

pub fn setup(s: &mut Setup) -> Result<(), String> {
    let db = Connection::open_sqlite("data.db", true)?;
    let q = Queue::with_sqlite(db)?;
    job(&q, "export", export);
    s.queue = Some(q.clone()); // for Studio to show
    let _ = QUEUE.set(q.clone());

    std::thread::spawn(move || loop {
        if q.work("default", 10) == 0 {
            std::thread::sleep(Duration::from_millis(500));
        } else {
            lyn::rt::publish("jobs");
        }
    });
    Ok(())
}
```

```rust
// ui/pages/exports.lynrs
use crate::bootstrap::queue;
use lyn::queue::DispatchOptions;

#[derive(Clone)]
pub struct JobState {
    pub status: String,
    pub percent: i64,
    pub message: String,
    pub result: Option<String>,
}

pub fn start_export(year: i64) -> Result<i64, String> {
    let data = Json::from_pairs([("year", Json::from(year))]);
    let once = DispatchOptions { unique_key: Some(format!("export.{year}")), ..DispatchOptions::default() };
    queue().dispatch("export", data, once)
}

pub fn export_state(id: i64) -> JobState {
    match queue().progress_for_owner(id, None) {
        Some(j) => JobState {
            status: j.status,
            percent: j.progress_pct as i64,
            message: j.progress_msg,
            result: j.result.and_then(|r| r.as_str().map(str::to_string)),
        },
        None => JobState { status: "unknown".into(), percent: 0, message: String::new(), result: None },
    }
}

#[route("GET", "/exports")]
pub fn Exports() -> Node {
    let mut error = state("");
    return (
        <main>
            <button onClick={|| match start_export(2026) {
                Ok(id) => navigate(format!("/exports/{id}")),
                Err(e) => error = e,
            }}>Export 2026</button>
            <p>{error}</p>
        </main>
    );
}

#[route("GET", "/exports/{id}")]
pub fn ExportPage(id: i64) -> Node {
    let mut job = live("jobs", export_state(id));
    return (
        <main>
            <progress max="100" value={job.percent}></progress>
            <p>{job.status}: {job.message}</p>
            {if let Some(link) = &job.result { <a href={link} download>Download</a> }}
        </main>
    );
}
```

The page follows the job with [`live()`](live.md), on one channel for all jobs. It asks every second or few, so it shows a job of a few seconds in one or two steps.

## Jobs

`Queue::with_sqlite(db)` keeps jobs in the table `_lyn_jobs`, so they survive a restart. `Queue::memory()` doesn't.

| On the queue | |
| --- | --- |
| `register(name, \|ctx, data\| ...)` | What the job does. `Err` makes it try again later |
| `dispatch(name, data, options)` | Adds a job and gives its id. `data` is JSON |
| `work("default", 10)` | Runs up to 10 jobs that are due, one after another, and gives how many |
| `progress_for_owner(id, owner)` | The job: `status`, `attempts`, `progress_pct`, `progress_msg`, `result`, `last_error` |
| `recent_for_owner(owner, 20)` | The last jobs of a user, and those without an owner |
| `failed()`, `retry(id)`, `forget(id)` | Jobs that gave up; start one again; remove one |
| `stats_json()` | How many are waiting, running, done and failed |

| `DispatchOptions` | Default | |
| --- | --- | --- |
| `queue` | `"default"` | Another queue needs a loop of its own that calls `work("mail", 10)` |
| `priority` | 0 | Higher goes first |
| `delay_secs` | 0 | Not before this many seconds |
| `max_attempts` | 3 | After an error it runs again in 2, then 4, then 8 seconds, ... |
| `unique_key` | none | While a job with this key waits or runs, `dispatch` gives its id and adds none |
| `owner_id` | none | Whose job it is. `progress_for_owner(id, Some(user))` then gives `None` to other users |

Anyone can ask for any id, so give a job an owner when its result isn't for everyone, and ask with `req.user_id`. `s.live.channel("job.*", q.job_guard());` lets the owner alone follow the
channel `job.7`, on which a queue with `q.attach_live(s.live.clone())` tells each step.

A job's status is `pending`, `reserved` (it runs), `completed` or `failed`. `ctx.progress(50, "Half way", None)` sets the number and the text.

### When the app stops

A job that was running when the app stopped runs again, a minute after it started, from the beginning. So a job should do no harm when it runs twice: check what is done already.

- **A running job is held for one minute.** When you start several loops for one queue, a longer job is taken by a second one while the first still works on it. Keep to one loop for each queue, or
  to short jobs.
- A panic ends the thread that runs the loop. Catch it, as `job` does above; a job that always panics without that is tried again every minute, without end.

### Looking at jobs

With `s.queue` set, [Studio](studio.md) shows the jobs with their progress and errors, and can run and retry them. The commands `lynrs queue:work` and the like
[don't know your app's jobs](cli.md#commands-that-dont-work-yet).

Jobs that are done stay in the table, and in memory. Remove old ones now and then, as below. `recent_for_owner("", n)` gives those without an owner; ask for each user's
by the user's id.

## Schedules

```rust
// in setup()
use lyn::http::middleware::now_unix;
use lyn::schedule::{unix_to_cron_time, Scheduler};

let tasks = Scheduler::new();
tasks.hourly("tidy jobs", || {
    for j in queue().recent_for_owner("", 10_000) {
        if j.status == "completed" { queue().forget(j.id); }
    }
    Ok(())
});
tasks.weekdays("report", 6, 30, || {
    queue().dispatch("export", Json::from_pairs([("year", Json::from(2026))]), Default::default()).map(|_| ())
});
tasks.call("every ten minutes", "*/10 * * * *", true, || Ok(()))?;

std::thread::spawn(move || loop {
    std::thread::sleep(std::time::Duration::from_secs(60 - now_unix() % 60));
    for (name, result) in tasks.run_due(&unix_to_cron_time(now_unix())) {
        if let Err(e) = result { eprintln!("schedule: {name}: {e}"); }
    }
});
```

| | |
| --- | --- |
| `every_minute(name, f)`, `hourly(name, f)` | `hourly` at minute 0 |
| `daily_at(name, 6, 30, f)`, `weekdays(name, 6, 30, f)` | Hour and minute; `weekdays` from Monday to Friday |
| `call(name, "0 3 1 * *", no_overlap, f)` | A cron expression: minute, hour, day, month, weekday (0 or 7 is Sunday). `*`, lists, ranges and steps work; names like `MON` don't |

**Times are UTC.** When both a day and a weekday are given, both must fit, unlike in cron.

`run_due` runs what is due in this minute, one task after another. While a long one runs, the next minutes pass unseen, so let a task dispatch a job rather than do the work. After a restart nothing is
made up for.

## Events inside the app

`lyn::live::EventBus` calls functions by the name of an event, at once and in the same thread:

```rust
// in setup()
use lyn::live::EventBus;

let bus = EventBus::new();
bus.on("order.placed", |_name, order| println!("order {}", order.to_json_string()));
bus.emit("order.placed", &Json::from(7));
```

`on("*", ...)` hears all events.

## Common mistakes

| What you see | Cause |
| --- | --- |
| Jobs stay `pending` | No loop calls `work` for their queue |
| `No handler registered for job 'exprt'` | The names in `register` and `dispatch` differ |
| A job runs twice at the same time | It takes longer than a minute, and there are several loops |
| A task runs at the wrong hour | Times are UTC |
