# Jobs and Schedules

A job is work that the visitor doesn't wait for: an export, a batch of mail. A schedule starts work at set times. The [setup file](getting-started.md#the-setup-file) says what the jobs and tasks are. A thread of the app can do them, as
here, or [another process](#who-does-the-jobs).

```rust
// app/boot.rs
use std::sync::OnceLock;
use std::time::Duration;
use lyn::queue::{JobContext, Queue};
use lyn::{Json, Setup};

static QUEUE: OnceLock<Queue> = OnceLock::new();

pub fn queue() -> &'static Queue {
    QUEUE.get().expect("setup() opens the queue")
}

fn export(ctx: &JobContext, data: &Json) -> Result<Json, String> {
    let year = data.get("year").and_then(Json::as_i64).ok_or("which year?")?;
    for part in 1..=4 {
        std::thread::sleep(Duration::from_millis(500)); // the work
        ctx.progress(part * 25, &format!("Part {part} of 4"), None);
    }
    Ok(Json::from(format!("/exports/{year}.csv")))
}

pub fn setup(s: &mut Setup) -> Result<(), String> {
    s.open_db()?;
    let q = s.open_queue()?; // in the database
    q.register("export", export);
    let _ = QUEUE.set(q.clone());

    std::thread::spawn(move || loop {
        if q.work("default", 10) == 0 {
            std::thread::sleep(Duration::from_millis(500));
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
    let mut job = live(format!("job.{id}"), export_state(id));
    return (
        <main>
            <progress max="100" value={job.percent}></progress>
            <p>{job.status}: {job.message}</p>
            {if let Some(link) = &job.result { <a href={link} download>Download</a> }}
        </main>
    );
}
```

The page follows the job with [`live()`](live.md): the queue tells the channel `job.7` of each step of job 7. The page asks every second or few, so it shows a job of a few seconds in one or two steps.

## Jobs

`s.open_queue()` keeps jobs in the table `_lyn_jobs` of the database that `s.open_db()` opened, so they survive a restart. `Queue::with_sqlite(db)` does it for another database, and `Queue::memory()` keeps
them in memory. For those two, set `s.queue = Some(q.clone());` yourself, and call `q.attach_live(s.live.clone());` so that pages can follow the jobs.

| On the queue | |
| --- | --- |
| `register(name, \|ctx, data\| ...)` | What the job does. After an `Err` or a panic it is tried again later |
| `dispatch(name, data, options)` | Adds a job and gives its id. `data` is JSON |
| `work("default", 10)` | Runs up to 10 jobs that are due, one after another, and gives how many |
| `find(id)`, `progress_for_owner(id, owner)` | The job: `status`, `attempts`, `progress_pct`, `progress_msg`, `result`, `last_error` |
| `recent(20)`, `recent_for_owner(owner, 20)` | The last jobs; those of a user, and those without an owner |
| `failed()`, `retry(id)`, `forget(id)` | Jobs that gave up; start one again; remove one |
| `stats_json()` | How many are waiting, running, done and failed |

| `DispatchOptions` | Default | |
| --- | --- | --- |
| `queue` | `"default"` | Another queue needs a worker of its own, such as a loop that calls `work("mail", 10)` |
| `priority` | 0 | Higher goes first |
| `delay_secs` | 0 | Not before this many seconds |
| `max_attempts` | 3 | After an error it runs again in 2, then 4, then 8 seconds, ... |
| `unique_key` | none | While a job with this key waits or runs, `dispatch` gives its id and adds none |
| `owner_id` | none | Whose job it is. `progress_for_owner(id, Some(user))` then gives `None` to other users |

Anyone can ask for any id, so give a job an owner when its result isn't for everyone, and ask with `req.user_id`. With `s.live.channel("job.*", q.job_guard());` in the setup, the owner alone can follow the job's channel.

A job's status is `pending`, `reserved` (it runs), `completed` or `failed`. `ctx.progress(50, "Half way", None)` sets the number and the text.

Of a job that failed, `progress_msg` and what `live()` gives to pages only say `The job failed`, while developing too, as an error can hold a path, SQL or an address. The reason is in the
terminal, in Studio, in `lynrs queue:failed` and in `last_error`, which isn't for pages. For an error that visitors may read, the job says so: `return Err(ctx.for_visitors("The file has no rows"));`.
A job whose data in the table can't be read fails at once, without running.

### Who does the jobs

Each job is done by one worker, however many there are: several threads, or several processes with the same database file.

| | |
| --- | --- |
| A thread of the app, as above | The simplest. Pages that follow a job with `live()` hear of it at once |
| `lynrs queue:work`, or `./app queue:work` with the [built program](building-and-deploying.md) | Does what is due in the queue `default`, or in another one with `--queue mail`, and ends. Start it from `cron`, and leave the thread out of the setup |

Pages that follow a job hear of it in both cases, as [live events](live.md#several-processes) are in the database too.

### When the app stops

A job that was running when the app stopped is tried again about a minute later, from the beginning. So a job should do no harm when it runs twice: check what is done already. Each try counts: after `max_attempts` the job has failed.

When the database is away as a job ends, the worker keeps how it went until that can be written down, and doesn't do the job again. `lynrs queue:work` ends only then.

A job can take as long as it needs: while it runs, its worker tells the queue three times a minute that it still has it.

### Looking at jobs

[Studio](studio.md) shows the jobs with their progress and errors, and can run and retry them. So do [the commands](cli.md#jobs-and-schedules) `queue:status`, `queue:failed` and `queue:retry`.

Jobs that are done stay in the table. Remove old ones now and then, as below.

## Schedules

```rust
// in setup()
let q = s.queue.clone().ok_or("no queue")?;
let jobs = q.clone();
s.schedule.hourly("tidy jobs", move || {
    for j in jobs.recent(10_000).iter().skip(1000) {
        if j.status == "completed" { jobs.forget(j.id); }
    }
    Ok(())
});
s.schedule.weekdays("report", 6, 30, move || {
    q.dispatch("export", Json::from_pairs([("year", Json::from(2026))]), Default::default()).map(|_| ())
});
s.schedule.call("every ten minutes", "*/10 * * * *", true, || Ok(()))?;
```

A task whose time can't be read, as in `call("report", "61 * * * *", ..)` or `daily_at("report", 24, 0, ..)`, doesn't keep the app from starting. It is there, never runs, and the scheduler, the log and Studio say why;
the other tasks run.

`lynrs schedule:list` shows them, and [Studio](studio.md#activity) when each runs next and how its last run went; it also runs one at once. Nothing runs them by itself. Have one of these do it:

- `./app schedule:work`, or `lynrs schedule:work`, which goes on until it is stopped;
- a line for `cron`, which runs what is due: `* * * * * cd /srv/shop && ./app schedule:run`;
- a thread of the app, started in the setup:

```rust
// in setup()
use lyn::http::middleware::now_unix;
use lyn::schedule::unix_to_cron_time;

let tasks = s.schedule.clone();
std::thread::spawn(move || loop {
    std::thread::sleep(std::time::Duration::from_secs(60 - now_unix() % 60));
    for (name, result) in tasks.run_due(&unix_to_cron_time(now_unix())) {
        if let Err(e) = result { eprintln!("schedule: {name}: {e}"); }
    }
});
```

With the app's database open (`s.open_db()`), a task that is still running isn't started again by another process, and runs once for a minute, also with several servers on one database file. `call` has a parameter for
that; the others do it always. Without a database, choose one of the two: with both, each task runs twice.

| | |
| --- | --- |
| `every_minute(name, f)`, `hourly(name, f)` | `hourly` at minute 0 |
| `daily_at(name, 6, 30, f)`, `weekdays(name, 6, 30, f)` | Hour and minute; `weekdays` from Monday to Friday |
| `call(name, "0 3 1 * *", no_overlap, f)` | A cron expression: minute, hour, day, month, weekday (0 or 7 is Sunday). `*`, lists, ranges, steps and names like `MON-FRI` and `JAN` work |

**Times are UTC.** When both a day and a weekday are given, both must fit, unlike in cron.

What is due in a minute runs one task after another. While a long one runs, the next minutes pass unseen, so let a task dispatch a job rather than do the work. After a restart nothing is
made up for. An `Err` or a panic is a failure of that task: the others run all the same.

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
| Jobs stay `pending` | Nothing works on their queue |
| `No handler registered for job 'exprt'` | The names in `register` and `dispatch` differ |
| A task runs twice | Two things run the schedule, and the setup has no `s.open_db()`: see [Schedules](#schedules) |
| A task doesn't run for a minute or two after a crash | It counts as running until 90 seconds after it was last heard of |
| A task runs at the wrong hour | Times are UTC |
