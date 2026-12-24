//! Studio's Activity pages with real processes: tasks that end their process, mails of a worker, what is kept and where,
//! and what is never kept. The app is `tests/activity_app`; each test runs it in a folder of its own.
#![cfg(all(feature = "sqlite", unix))]

mod common;
mod contract;

use std::os::unix::fs::PermissionsExt;
use std::path::{Path, PathBuf};
use std::process::{Command, Output};
use std::time::{Duration, Instant};

use common::{program, Server};
use lyn::Json;

const JSON: &str = "Content-Type: application/json";
const DANGEROUS: [(&str, &str); 1] = [("DANGEROUS", "1")];

struct App {
    dir: PathBuf,
    exe: &'static Path,
}

impl App {
    fn new(name: &str) -> Self {
        let (dir, exe) = common::app_in("tests/activity_app", &format!("activity/{name}"), "APP_NAME=Shop\nAPP_ENV=development\nAPP_KEY=abcdefabcdefabcdefabcdefabcdefab\n");
        Self { dir, exe }
    }

    fn serve(&self, env: &[(&str, &str)]) -> Server {
        Server::start_in(&self.dir, self.exe, env)
    }

    /// One of the app's commands, as its own process.
    fn run(&self, args: &[&str], env: &[(&str, &str)]) -> Output {
        let mut c = Command::new(self.exe);
        for k in ["LYN_ENV", "APP_ENV"] {
            c.env_remove(k);
        }
        c.current_dir(&self.dir).args(args).envs(env.iter().copied()).output().unwrap()
    }

    fn effects(&self) -> String {
        std::fs::read_to_string(self.dir.join("effects.txt")).unwrap_or_default()
    }

    fn times(&self, what: &str) -> usize {
        self.effects().lines().filter(|l| *l == what).count()
    }

    #[track_caller]
    fn until(&self, what: &str, f: impl Fn() -> bool) {
        let end = Instant::now() + Duration::from_secs(40);
        while !f() {
            assert!(Instant::now() < end, "{what}");
            std::thread::sleep(Duration::from_millis(20));
        }
    }

    fn studio(&self) -> PathBuf {
        self.dir.join(".lyn-cache/studio")
    }

    fn kept(&self) -> usize {
        std::fs::read_dir(self.studio().join("mail")).map_or(0, |d| d.count())
    }

    /// The files of runs that go on, and of those that a server waits for.
    fn runs(&self) -> Vec<String> {
        std::fs::read_dir(self.studio().join("runs")).into_iter().flatten().flatten().map(|e| e.file_name().to_string_lossy().into_owned()).filter(|n| !n.ends_with(".lock")).collect()
    }
}

#[track_caller]
fn ask(s: &Server, method: &str, what: &str, body: &str) -> (u16, Json) {
    let (status, _, b) = s.ask(method, &format!("/_lyn/studio/api/{what}"), &["X-Lyn-Studio: 1", JSON], body);
    let j = Json::parse(&b).unwrap_or_else(|e| panic!("{what}: {e}: {b}"));
    if status == 200 {
        contract::check(what.split('?').next().unwrap(), &j);
    }
    (status, j)
}

#[track_caller]
fn get(s: &Server, what: &str) -> Json {
    let (status, j) = ask(s, "GET", what, "");
    assert_eq!(status, 200, "{what}: {}", j.to_json_string());
    j
}

fn list(j: &Json) -> &[Json] {
    j.as_array().unwrap_or(&[])
}

/// What Run now of a task answers: its status and error.
#[track_caller]
fn run_now(s: &Server, id: &str) -> (String, Option<String>) {
    let (status, j) = ask(s, "POST", "schedules/run", &Json::from_pairs([("id", Json::from(id))]).to_json_string());
    assert_eq!(status, 200, "{id}: {}", j.to_json_string());
    assert_eq!(j["ok"].as_bool(), Some(matches!(j["status"].as_str(), Some("ran" | "running"))));
    (j["status"].as_str().unwrap().into(), j["error"].as_str().map(str::to_string))
}

#[track_caller]
fn id_of(s: &Server, name: &str) -> String {
    list(&get(s, "schedules")["tasks"]).iter().find(|t| t["name"].as_str() == Some(name)).unwrap_or_else(|| panic!("no task {name}"))["id"].as_str().unwrap().to_string()
}

fn task(s: &Server, name: &str) -> Json {
    list(&get(s, "schedules")["tasks"]).iter().find(|t| t["name"].as_str() == Some(name)).unwrap().clone()
}

fn ran() -> (String, Option<String>) {
    ("ran".into(), None)
}

fn failed(why: &str) -> (String, Option<String>) {
    ("failed".into(), Some(why.into()))
}

#[test]
fn a_task_may_do_anything() {
    let app = App::new("tasks");
    let mut s = app.serve(&DANGEROUS);
    let id = |name: &str| id_of(&s, name);

    assert_eq!((run_now(&s, &id("works")), app.times("works")), (ran(), 1));
    // The same once more in this minute, and in the minute that the scheduler runs it in: neither is the other's
    assert_eq!((run_now(&s, &id("works")), app.times("works")), (ran(), 2));
    let out = app.run(&["schedule:run"], &[]);
    let said = String::from_utf8_lossy(&out.stdout);
    assert!(said.contains("works: done") && said.contains("throws: failed: ") && said.contains("panics: failed: it panicked: no paper") && !out.status.success(), "{out:?}");
    assert_eq!((app.times("works"), app.times("first twin"), app.times("second twin"), app.times("never")), (3, 1, 1, 0), "all of them, whatever the others do");
    app.run(&["schedule:run"], &[]);
    assert!(app.times("works") <= 4, "once for a minute");
    let before = app.times("works");
    assert_eq!((run_now(&s, &id("works")), app.times("works")), (ran(), before + 1));

    // What goes wrong, in the list too
    let throws = run_now(&s, &id("throws"));
    assert_eq!(throws, failed("No space left at redis://••••••••@host/0"));
    assert_eq!(run_now(&s, &id("panics")), failed("it panicked: no paper"));
    assert_eq!(run_now(&s, &id("exits")), failed("The task ended its process (exit code 3)"));
    assert_eq!(run_now(&s, &id("crashes")), failed("The task ended its process (signal 6)"));
    let t = task(&s, "crashes");
    assert_eq!((t["running"].as_bool(), t["lastRun"]["status"].as_str(), t["lastRun"]["durationMs"].to_json_string().as_str(), t["lastRun"]["error"].as_str()), (Some(false), Some("failed"), "null", Some("The task's process ended before it finished")));
    assert_eq!(run_now(&s, &id("crashes")).0, "failed", "it can run again");
    // A program that a task started goes on, and holds nothing
    let start = Instant::now();
    for _ in 0..2 {
        assert_eq!(run_now(&s, &id("leaves a program")), failed("The task ended its process (signal 6)"));
    }
    assert!(start.elapsed() < Duration::from_secs(15) && app.times("leaves a program") == 2);
    // One that removes Studio's own files too: its answer has nowhere to go
    assert_eq!((run_now(&s, &id("cleans up too much")).0, app.times("cleans up too much")), ("failed".into(), 1));
    assert_eq!(run_now(&s, &id("works")), ran());
    // What it left open is rolled back
    assert_eq!(run_now(&s, &id("leaves a transaction")), ran());
    assert_eq!(get(&s, "db/rows?table=orders")["total"].as_i64(), Some(0));

    // Two of one name are two, and an id is one of a task that is there
    let all = get(&s, "schedules");
    let twins: Vec<&str> = list(&all["tasks"]).iter().filter(|t| t["name"].as_str() == Some("twin")).map(|t| t["id"].as_str().unwrap()).collect();
    let (one, two) = (app.times("first twin"), app.times("second twin"));
    assert_eq!((twins.len(), run_now(&s, twins[1]), app.times("first twin"), app.times("second twin")), (2, ran(), one, two + 1));
    for wrong in ["", "0", "0:other", "99:works", "../../.env"] {
        assert!(matches!(ask(&s, "POST", "schedules/run", &Json::from_pairs([("id", Json::from(wrong))]).to_json_string()).0, 400 | 404), "{wrong}");
    }
    // A date that never comes
    let never = task(&s, "never");
    assert_eq!((never["nextRun"].to_json_string().as_str(), run_now(&s, &id("never")), app.times("never")), ("null", ran(), 1));
    let mails = run_now(&s, &id("mails é \"now\""));
    assert_eq!((mails, list(&get(&s, "mail")["messages"]).len()), (ran(), app.kept()));
    assert!(s.runs() && s.get("/").0 == 200, "the server is as it was");

    // After a restart the last runs are still there, those of the scheduler too
    drop(s);
    let s = app.serve(&DANGEROUS);
    assert_eq!((task(&s, "throws")["lastRun"]["error"].as_str(), task(&s, "works")["lastRun"]["status"].as_str()), (throws.1.as_deref(), Some("ran")));
    assert_eq!(app.runs(), [""; 0], "no answer is left");

    // A time that can't be read: the app starts, and says why this task never runs
    let odd = task(&s, "odd");
    let why = "Cron expression 'every day' must have exactly 5 fields";
    assert_eq!((odd["expression"].as_str(), odd["problem"].as_str(), odd["nextRun"].is_null(), app.times("odd")), (Some("every day"), Some(why), true, 0));
    assert!(said.contains(&format!("odd: failed: it didn't run: {why}")), "{said}");
    assert!(String::from_utf8_lossy(&app.run(&["schedule:list"], &[]).stdout).contains(&format!("odd (never runs: {why})")));
    let again = app.run(&["--port", &s.port.to_string()], &[]); // (its port is taken, so it ends after its start)
    let log = String::from_utf8_lossy(&again.stderr);
    assert!(log.contains(&format!("the task odd never runs: {why}")) && log.contains("can't listen") && !log.contains("the task never never"), "{log}");
}

#[test]
fn the_same_task_at_once() {
    let app = App::new("at once");
    let s = app.serve(&DANGEROUS);
    let (waits, works) = (id_of(&s, "waits"), id_of(&s, "works"));
    std::thread::scope(|scope| {
        let first = scope.spawn(|| run_now(&s, &waits));
        app.until("it begins", || app.times("began") == 1);
        assert_eq!(task(&s, "waits")["running"].as_bool(), Some(true));
        assert_eq!(run_now(&s, &waits), ("skipped".into(), Some("Not run: it is still running".into())));
        // Neither the scheduler nor another server has it run beside itself; another task runs
        let out = app.run(&["schedule:run"], &DANGEROUS);
        assert!(!String::from_utf8_lossy(&out.stdout).contains("waits: done"), "{out:?}");
        let other = app.serve(&DANGEROUS);
        assert_eq!((run_now(&other, &waits).0, run_now(&other, &works).0, run_now(&s, &works).0), ("skipped".into(), "ran".into(), "ran".into()));
        assert_eq!(app.times("began"), 1);
        std::fs::write(app.dir.join("go"), "").unwrap();
        assert_eq!(first.join().unwrap(), ran());
        // Whoever sees that a run has ended can run it at once, also when another server started it
        for _ in 0..10 {
            let before = app.times("works");
            let one = scope.spawn(|| run_now(&s, &works));
            app.until("it runs", || app.times("works") > before);
            app.until("it ends", || task(&other, "works")["running"].as_bool() == Some(false));
            assert_eq!((run_now(&other, &works), one.join().unwrap()), (ran(), ran()));
        }
    });
    assert_eq!((app.times("waited"), task(&s, "waits")["running"].as_bool(), task(&s, "waits")["lastRun"]["status"].as_str()), (1, Some(false), Some("ran")));
    assert_eq!((run_now(&s, &waits), app.times("waited")), (ran(), 2));
}

/// The server ends while a task that it started goes on: that isn't lost, and isn't started twice.
#[test]
fn a_restart_while_a_task_runs() {
    let app = App::new("restart");
    let s = app.serve(&DANGEROUS);
    let both = ["waits", "waits too"];
    let ids = both.map(|t| id_of(&s, t));
    std::thread::scope(|scope| {
        let asked = ids.each_ref().map(|id| {
            let (s, body) = (&s, Json::from_pairs([("id", Json::from(id.as_str()))]).to_json_string());
            scope.spawn(move || std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| s.ask("POST", "/_lyn/studio/api/schedules/run", &["X-Lyn-Studio: 1", JSON], &body))).is_ok())
        });
        app.until("they begin", || app.times("began") == 1 && app.times("began too") == 1);
        // SAFETY: the process of this test's own server
        unsafe extern "C" { fn kill(pid: i32, signal: i32) -> i32; }
        assert_eq!(unsafe { kill(s.id() as i32, 9) }, 0);
        for a in asked {
            let _ = a.join();
        }
    });
    drop(s);
    let answers = || app.runs().iter().filter(|n| n.ends_with(".answer")).count();
    assert_eq!((answers(), app.runs().len()), (2, 4), "what it waited for, and that both go on");
    let s = app.serve(&DANGEROUS);
    assert_eq!((answers(), app.runs().len()), (0, 2), "a server that starts removes what the other one left");
    for (name, id) in both.iter().zip(&ids) {
        assert_eq!((task(&s, name)["running"].as_bool(), run_now(&s, id).0), (Some(true), "skipped".into()), "{name}");
    }
    std::fs::write(app.dir.join("go"), "").unwrap();
    for (name, id) in both.iter().zip(&ids) {
        app.until("it ends", || task(&s, name)["running"].as_bool() == Some(false));
        let (began, waited) = (name.replace("waits", "began"), name.replace("waits", "waited"));
        assert_eq!((app.times(&began), app.times(&waited), task(&s, name)["lastRun"]["status"].as_str()), (1, 1, Some("ran")), "{name}");
        assert_eq!(run_now(&s, id), ran(), "{name}");
    }
    app.until("no file is left", || app.runs().is_empty());
}

/// An app that starts slowly runs the task all the same, once.
#[test]
fn an_app_that_takes_long_to_start() {
    let app = App::new("slow");
    let s = app.serve(&[("STARTS_SLOWLY", "1500")]);
    let start = Instant::now();
    assert_eq!((run_now(&s, &id_of(&s, "works")), app.times("works")), (ran(), 1));
    assert!(start.elapsed() > Duration::from_millis(1400));
}

#[test]
fn mails_are_kept_as_they_went_out() {
    let app = App::new("mails");
    let s = app.serve(&[]);
    let mail = |kind: &str| s.call("mail", &format!("[\"{kind}\"]")).as_str().unwrap().to_string();
    let all = || list(&get(&s, "mail")["messages"]).to_vec();
    let one = |m: &Json| get(&s, &format!("mail/message?id={}", m["id"].as_str().unwrap()));
    assert_eq!(all().len(), 0);

    assert_eq!(mail("plain"), "sent");
    let m = one(&all()[0]);
    assert_eq!((m["from"].as_str(), m["to"].to_json_string().as_str(), m["subject"].as_str(), m["status"].as_str(), m["transport"].as_str()), (Some("Shop <shop@example.com>"), r#"["Ann <ann@example.com>"]"#, Some("Your order"), Some("logged"), Some("log")));
    assert!(m["html"].as_str().unwrap().contains("token=abc") && m["text"].as_str() == Some("Hello") && m["cut"].as_bool() == Some(false));
    // The mail in the log has the headers that are shown: they weren't made a second time
    let log = std::fs::read_to_string(app.dir.join("storage/mail.log")).unwrap();
    for h in list(&m["headers"]) {
        assert!(log.contains(&format!("{}: {}", h["name"].as_str().unwrap(), h["value"].as_str().unwrap().split(';').next().unwrap())), "{} in {log}", h.to_json_string());
    }
    // An attachment by its name and size, and one that failed with a password that is nowhere
    mail("attached");
    let m = one(&all()[0]);
    assert_eq!(m["attachments"].to_json_string(), r#"[{"name":"list.csv","type":"text/csv","bytes":20}]"#);
    assert!(!m.to_json_string().contains("a-secret-of"));
    assert_ne!(mail("down"), "sent");
    let m = one(&all()[0]);
    assert!(m["status"].as_str() == Some("failed") && m["error"].as_str().is_some_and(|e| !e.is_empty() && !e.contains("S3cr") && !e.contains("et@1")), "{}", m.to_json_string());
    // 300 KiB of HTML
    mail("large");
    let m = one(&all()[0]);
    let html = m["html"].as_str().unwrap();
    assert!(m["cut"].as_bool() == Some(true) && html.ends_with('…') && html.len() <= 256 * 1024 + 3 && html.len() > 255 * 1024 && m["text"].is_null(), "{}", html.len());
    assert_eq!(m["subject"].as_str().unwrap().chars().count(), 1001, "and …");
    // Neither one that was refused, nor a test's own
    let before = all().len();
    assert_ne!(mail("bad address"), "sent");
    assert_eq!((mail("fake").as_str(), all().len()), ("sent", before));
    // Only of the worker's process, which is another one
    s.call("mail_later", r#"["plain"]"#);
    assert_eq!(all().len(), before);
    let out = app.run(&["queue:work"], &[]);
    assert!(out.status.success() && all().len() == before + 1, "{out:?}");

    for id in ["../../.env", "..%2F..%2F.env", "%00", "1", "../on.json"] {
        let (status, _) = ask(&s, "GET", &format!("mail/message?id={id}"), "");
        assert_eq!(status, 404, "{id}");
    }
    // Nobody else on this computer reads them
    for (at, mode) in [("", 0o700), ("mail", 0o700), ("on.json", 0o600)] {
        assert_eq!(std::fs::metadata(app.studio().join(at)).unwrap().permissions().mode() & 0o777, mode, "{at}");
    }
    for f in std::fs::read_dir(app.studio().join("mail")).unwrap().flatten() {
        assert_eq!(f.metadata().unwrap().permissions().mode() & 0o777, 0o600, "{:?}", f.file_name());
    }
    assert_eq!(std::fs::metadata(app.dir.join("storage/mail.log")).unwrap().permissions().mode() & 0o777, 0o600);

    // Sixty: the newest fifty stay, after a restart too
    assert_eq!(mail("60"), "sent");
    drop(s);
    let s = app.serve(&[]);
    let list_ = list(&get(&s, "mail")["messages"]).to_vec();
    assert_eq!((list_.len(), list_[0]["subject"].as_str(), list_[49]["subject"].as_str(), app.kept()), (50, Some("Number 59"), Some("Number 10"), 50));
    assert_eq!((ask(&s, "POST", "mail/clear", "{}").0, list(&get(&s, "mail")["messages"]).len(), app.kept()), (200, 0, 0));
    assert!(app.dir.join("storage/mail.log").is_file(), "the app's own log is the app's");
}

/// Where it isn't clear that a developer looks at it, no mail of anybody is written down a second time.
#[test]
fn what_is_never_kept() {
    let app = App::new("never");
    let work = |env: &[(&str, &str)]| {
        let s = app.run(&["schedule:run"], env);
        assert!(String::from_utf8_lossy(&s.stdout).contains("mails é \"now\": done"), "the mail goes out: {s:?}");
        // (each minute runs once)
        std::fs::remove_dir_all(app.dir.join("database")).unwrap();
        common::copy(&program("tests/activity_app").0.join("database"), &app.dir.join("database"));
    };
    let on = app.studio().join("on.json");
    // Nobody has opened Studio here
    work(&[]);
    assert!(!app.studio().exists() || app.kept() == 0);
    // In production neither the server nor a worker keeps anything
    let production = [("LYN_ENV", "production"), ("APP_KEY", "0123456789abcdef0123456789abcdef")];
    {
        let s = app.serve(&production);
        assert_eq!((s.call("mail", r#"["plain"]"#).as_str().map(str::to_string), s.get("/_lyn/studio").0), (Some("sent".into()), 404));
        work(&production);
        assert!(!on.exists() && app.kept() == 0);
    }
    drop(app.serve(&[]));
    assert!(on.is_file());
    work(&production);
    assert_eq!(app.kept(), 0, "also with the folder of a developer");
    work(&[]);
    assert_eq!(app.kept(), 1);
    // A folder that was copied from another computer: nothing is added, and nothing is taken away
    let mine = std::fs::read_to_string(&on).unwrap();
    let j = Json::parse(&mine).unwrap();
    std::fs::write(&on, mine.replace(j["machine"].as_str().unwrap(), "another-computer")).unwrap();
    work(&[]);
    assert_eq!(app.kept(), 1);
    // The time is over: what was there goes
    std::fs::write(&on, mine.replace(&j["until"].to_json_string(), "1700000000")).unwrap();
    work(&[]);
    assert_eq!(app.kept(), 0);
    for broken in ["", "[]", "{\"machine\":7}", "not json"] {
        std::fs::write(&on, broken).unwrap();
        work(&[]);
        assert_eq!(app.kept(), 0, "{broken}");
    }
    // A folder that nobody can write to: the mail goes out, and the page still opens
    let s = app.serve(&[]);
    std::fs::set_permissions(app.studio(), std::fs::Permissions::from_mode(0o500)).unwrap();
    let _ = std::fs::remove_dir_all(app.studio().join("mail"));
    assert_eq!(s.call("mail", r#"["plain"]"#).as_str(), Some("sent"));
    assert_eq!(ask(&s, "GET", "mail", "").0, 200);
    assert_eq!(run_now(&s, &id_of(&s, "works")), ran());
    std::fs::set_permissions(app.studio(), std::fs::Permissions::from_mode(0o700)).unwrap();
}

#[test]
fn events_of_every_process() {
    let app = App::new("live");
    let s = app.serve(&[]);
    let live = || get(&s, "live");
    let first = live();
    assert_eq!((first["transport"].as_str(), first["scope"].as_str(), first["events"].to_json_string().as_str(), first["error"].is_null()), (Some("database"), Some("shared"), "[]", true));
    assert_eq!(first["channels"].to_json_string(), r#"[{"name":"orders","pattern":false,"subscribers":null},{"name":"orders:*","pattern":true,"subscribers":null}]"#);
    let send = |channel: &str, payload: &str| ask(&s, "POST", "live/send", &Json::from_pairs([("channel", Json::from(channel)), ("payload", Json::from(payload))]).to_json_string());
    let newest = || list(&live()["events"])[0].clone();
    for (payload, shown) in [(r#"{"n": 9007199254740993}"#, r#"{"n":9007199254740993}"#), (r#""</script>\u0000""#, r#""</script>\u0000""#), (" \n", "null"), ("{\"b\":1,\"a\":2}", "{\"b\":1,\"a\":2}")] {
        assert_eq!(send(" orders ", payload), (200, Json::parse(r#"{"ok":true,"registered":true}"#).unwrap()));
        let e = newest();
        assert_eq!((Json::parse(e["payload"].as_str().unwrap()).unwrap().to_json_string(), e["channel"].as_str()), (Json::parse(shown).unwrap().to_json_string(), Some("orders")));
    }
    let long = format!("\"{}\"", "é".repeat(4600)); // 9 KiB
    send("orders:7", &long);
    let cut = newest()["payload"].as_str().unwrap().to_string();
    assert!(cut.ends_with('…') && cut.len() <= 8 * 1024 + 3 && cut.len() > 8 * 1024 - 3, "{}", cut.len());
    let exact = |n: usize| format!("\"{}\"", "x".repeat(n - 2));
    assert_eq!((send("orders", &exact(64 * 1024)).0, send("orders", &exact(64 * 1024 + 1)).0), (200, 422));
    assert_eq!((send("orders:*", "1").0, send("", "1").0, send("orders", "{no").0, send("orders", "1e400").0), (422, 400, 422, 422));
    assert_eq!(send("job:17", "1").1["registered"].as_bool(), Some(false));
    // Sixty of the app's own: the last fifty, newest first, and those of another process after a restart
    s.call("tell", r#"["orders", 60]"#);
    let l = live();
    let ns: Vec<&str> = list(&l["events"]).iter().map(|e| e["payload"].as_str().unwrap()).collect();
    assert_eq!((ns.len(), ns[0], ns[49]), (50, r#"{"n":59}"#, r#"{"n":10}"#));
    assert!(list(&l["channels"]).iter().any(|c| c["name"].as_str() == Some("job:17")));
    drop(s);
    let s = app.serve(&[]);
    assert_eq!(list(&get(&s, "live")["events"]).len(), 50);
}

/// What a page shows may be older than the newest event when it is ready: it asks from the number that was the newest before it
/// read anything, and so do the layouts around it.
#[test]
fn what_happens_while_a_page_is_made() {
    let app = App::new("while");
    let s = app.serve(&[]);
    let after = |n: i64| {
        let (status, body) = s.get(&format!("/_lyn/live?channels=orders&since={n}"));
        assert_eq!(status, 200, "{body}");
        let j = Json::parse(&body).unwrap();
        (j["cursor"].as_i64().unwrap(), list(&j["events"]).len())
    };
    let numbers = |page: &str| -> Vec<i64> { page.split("\"cursor\":").skip(1).map(|t| t[..t.find(|c: char| !c.is_ascii_digit()).unwrap()].parse().unwrap()).collect() };
    // Before there was any event: all that will be kept
    assert_eq!(numbers(&s.get("/").1), [0, 0]);
    s.call("tell", r#"["orders", 3]"#);
    let (before, n) = after(0);
    assert!(before > 0 && n == 3);
    let page = std::thread::scope(|t| {
        let page = t.spawn(|| s.get("/slow").1);
        app.until("the page reads", || app.times("began to read on") == 1);
        assert_eq!(s.call("order", "[]").as_i64(), Some(1));
        std::fs::write(app.dir.join("go"), "").unwrap();
        page.join().unwrap()
    });
    // (the layout is made after the page)
    let shows = |id: &str| page.split(&format!("<b id=\"{id}\"><!--pe:t:0-->")).nth(1).and_then(|t| t.split('<').next());
    assert_eq!((shows("slow"), shows("all")), (Some("0"), Some("1")), "{page}");
    assert_eq!(numbers(&page), [before, before]);
    let (now, n) = after(before);
    assert!(now > before && n == 1, "it hears of the order");
    assert_eq!(numbers(&s.get("/").1), [now, now], "and one that begins now doesn't load again what it has");

    if let Some(dir) = common::cases_of_pages("live-pages", &[]).filter(|_| common::has_jsdom()) {
        assert_eq!(common::node(&dir, &["live.js", &format!("http://127.0.0.1:{}", s.port)], &[]), (true, "ok\n".into()));
    }
}

/// Every read there is, and the database is as it was.
#[test]
fn reads_change_nothing() {
    let app = App::new("reads");
    let s = app.serve(&[]);
    s.call("tell", r#"["orders", 1]"#);
    let all = || {
        let o = Command::new("sqlite3").arg(app.dir.join("database/app.sqlite")).arg(".dump").output();
        o.ok().filter(|o| o.status.success()).map(|o| String::from_utf8_lossy(&o.stdout).into_owned())
    };
    let before = all();
    for what in ["overview", "routes", "services", "middlewares", "impersonation", "graph", "db/tables", "db/rows?table=orders", "migrations", "queue", "live", "schedules", "mail", "cache", "ui/catalog", "diagnostics", "profiler"] {
        for c in ["", "default"] {
            if c.is_empty() || what.starts_with("db/") || what == "migrations" {
                get(&s, &if c.is_empty() { what.to_string() } else { format!("{what}{}connection={c}", if what.contains('?') { "&" } else { "?" }) });
            }
        }
    }
    assert_eq!(ask(&s, "GET", "db/tables?connection=other", "").0, 404);
    assert_eq!(all(), before);
    if before.is_none() {
        println!("no sqlite3 here: only the answers were read");
    }
}
