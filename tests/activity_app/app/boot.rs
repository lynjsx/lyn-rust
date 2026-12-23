//! Tasks, mails, jobs and live events of every kind, for Studio's Activity pages (`tests/activity.rs`). What the tasks
//! did is in `effects.txt`; one that waits does so until there is a file `go`.
use std::io::Write;
use std::sync::OnceLock;
use std::time::{Duration, Instant};

use lyn::db::Connection;
use lyn::live::LiveHub;
use lyn::mail::{Mailer, Message};
use lyn::queue::{DispatchOptions, Queue};
use lyn::{Json, Setup};

pub struct Parts {
    pub db: Connection,
    pub live: LiveHub,
    pub queue: Queue,
}
static PARTS: OnceLock<Parts> = OnceLock::new();

pub fn parts() -> &'static Parts {
    PARTS.get().expect("setup() makes them")
}

/// (In one piece: tasks of two processes may write at the same time.)
pub fn did(what: &str) -> Result<(), String> {
    std::fs::File::options().create(true).append(true).open("effects.txt").and_then(|mut f| f.write_all(format!("{what}\n").as_bytes())).map_err(|e| e.to_string())
}

/// (A minute at most, so that a run of the tests that was stopped leaves no program behind.)
pub fn wait(which: &str) -> Result<(), String> {
    did(&format!("began{which}"))?;
    let end = Instant::now() + Duration::from_secs(60);
    while !std::path::Path::new("go").exists() {
        if Instant::now() > end {
            return Err("nobody said go".into());
        }
        std::thread::sleep(Duration::from_millis(20));
    }
    did(&format!("waited{which}"))
}

/// Sends a mail of a kind: what the caller hears.
pub fn send(kind: &str) -> Result<(), String> {
    let log = Mailer::log_to("storage/mail.log");
    let usual = Message::new("Shop <shop@example.com>", "Ann <ann@example.com>", "Your order").text("Hello").html("<p>Hello <a href=\"https://shop.example/?token=abc\">you</a></p>");
    match kind {
        "plain" => log.send(&usual),
        "attached" => log.send(&usual.attach("list.csv", "text/csv", b"a-secret-of-the-list".to_vec())),
        "large" => log.send(&Message::new("shop@example.com", "ann@example.com", "é".repeat(2000)).html("é".repeat(150 * 1024))),
        "bad address" => log.send(&Message::new("shop@example.com", "no address", "x").text("x")),
        "down" => Mailer::smtp("127.0.0.1", 1, Some("app".into()), Some("S3cr/et@1".into()), false).send(&usual),
        "fake" => Mailer::fake().0.send(&usual),
        n => (0..n.parse::<usize>().map_err(|e| e.to_string())?).try_for_each(|i| log.send(&Message::new("shop@example.com", "ann@example.com", format!("Number {i}")).text("x"))),
    }
}

pub fn setup(s: &mut Setup) -> Result<(), String> {
    if let Some(ms) = s.env.get("STARTS_SLOWLY") {
        std::thread::sleep(Duration::from_millis(ms.parse().unwrap_or(0)));
    }
    let db = s.open_db()?;
    s.migrate()?;
    s.live.channel("orders", |_, _| true);
    s.live.channel("orders:*", |_, _| true);
    let queue = s.open_queue()?;
    queue.register("mail", |_, data| send(data["kind"].as_str().unwrap_or("plain")).map(|_| Json::Null));
    let _ = PARTS.set(Parts { db: db.clone(), live: s.live.clone(), queue });

    let t = &s.schedule;
    t.every_minute("works", || {
        println!("printed by the task");
        did("works")
    });
    t.every_minute("throws", || Err("No space left at redis://app:S3cr/et@1@host/0".into()));
    t.every_minute("panics", || panic!("no paper"));
    if s.env.get("DANGEROUS").is_some() {
        t.every_minute("exits", || std::process::exit(3));
        t.every_minute("crashes", || std::process::abort());
        // (the program goes on after the task has crashed)
        t.every_minute("leaves a program", || {
            did("leaves a program")?;
            std::process::Command::new("sleep").arg("20").spawn().map_err(|e| e.to_string())?;
            std::process::abort()
        });
        t.every_minute("cleans up too much", || {
            for f in std::fs::read_dir(".lyn-cache/studio/runs").map_err(|e| e.to_string())?.flatten() {
                std::fs::remove_file(f.path()).map_err(|e| e.to_string())?;
            }
            did("cleans up too much")
        });
        t.every_minute("waits", || wait(""));
        // (one that may run several times at once: only Run now has a lock for it)
        t.call("waits too", "0 0 31 2 *", false, || wait(" too"))?;
        t.every_minute("leaves a transaction", || parts().db.exec("BEGIN; INSERT INTO orders (title) VALUES ('half')"));
    }
    t.every_minute("twin", || did("first twin"));
    t.every_minute("twin", || did("second twin"));
    t.every_minute("mails é \"now\"", || send("plain"));
    t.call("never", "0 0 31 2 *", true, || did("never"))?;
    // (nobody can read this time: the app starts all the same)
    t.call("odd", "every day", true, || did("odd"))?;
    Ok(())
}

pub fn later(kind: &str) -> Result<i64, String> {
    parts().queue.dispatch("mail", Json::from_pairs([("kind", Json::from(kind))]), DispatchOptions::default())
}
