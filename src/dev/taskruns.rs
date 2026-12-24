//! Run now, on Studio's Schedules page. A task may call `exit`, crash, or panic in a build with `panic = "abort"`, and none
//! of that may end the server: it runs in a process of its own, `schedule:run` of the app's own program. What to run goes
//! to it through a pipe, which keeps it until it is read, however long the app takes to start; it writes its answer into a
//! file that the server made and has locked for as long as it waits, so that a server that starts can tell which of these
//! files are left of one that died. In a program written by hand, which has no such command, it runs in a thread of the server.

use std::collections::BTreeSet;
use std::fs::{self, File};
use std::io::Write;
use std::path::{Path, PathBuf};
use std::process::{Child, Command, ExitStatus, Stdio};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use super::activity::{ActivityStore, age, files, hundredths, reason, task_keys};
use super::lock;
use crate::json::Json;
use crate::schedule::{Ended, Scheduler};
use crate::sync::Held;

const SKIPPED: &str = "Not run: it is still running";

/// The app's tasks, for Studio.
#[derive(Clone)]
pub(crate) struct TaskRuns {
    pub schedule: Scheduler,
    pub store: ActivityStore,
    /// The app's program and its folder, when it has the command `schedule:run`
    pub program: Option<(PathBuf, PathBuf)>,
    /// How long an answer waits for the end of a task
    pub wait: Duration,
    /// Where a run gets a folder of its own when the store has none
    temp: PathBuf,
    /// The tasks that Run now of this process runs, by their keys
    busy: Arc<Mutex<BTreeSet<String>>>,
}

/// A task that Run now runs: another one is skipped until it is gone.
struct Turn(Arc<Mutex<BTreeSet<String>>>, String);

impl Drop for Turn {
    fn drop(&mut self) {
        self.0.lock().held().remove(&self.1);
    }
}

/// The file for the answer with this server's lock, and the folder made for it when the store has none. They are gone with
/// the run, also with one that doesn't start.
struct Files {
    file: PathBuf,
    folder: Option<PathBuf>,
    _mine: Option<File>,
}

impl Files {
    fn new(file: PathBuf, folder: Option<PathBuf>) -> std::io::Result<Self> {
        let mut files = Self { file, folder, _mine: None };
        let mut f = lock::new_file(&files.file)?;
        lock::wait(&f);
        // (JSON may begin with a space. An empty file is one that is about to be locked)
        f.write_all(b" ")?;
        files._mine = Some(f);
        Ok(files)
    }
}

impl Drop for Files {
    fn drop(&mut self) {
        let _ = fs::remove_file(&self.file);
        if let Some(f) = &self.folder {
            let _ = fs::remove_dir_all(f); // (its lock is in there too)
        }
    }
}

/// Removes what servers left that died while they waited for a run: the files that nobody has locked any more. `temp` is
/// where a run gets a folder of its own when the store can't have one.
pub(crate) fn tidy(store: &ActivityStore, temp: &Path) {
    if let Some(folder) = store.runs_folder() {
        for f in files(&folder, ".answer").iter().filter(|f| is_left(f)) {
            let _ = fs::remove_file(f);
        }
        return;
    }
    let is_ours = |f: &Path| f.file_name().and_then(|n| n.to_str()?.strip_prefix(FOLDER)).is_some_and(|n| n.len() == 24 && n.bytes().all(|b| b.is_ascii_hexdigit()));
    for folder in files(temp, "").iter().filter(|f| is_ours(f) && lock::is_own_folder(f)) {
        let its = files(folder, ".answer");
        if its.iter().all(|f| is_left(f)) && (!its.is_empty() || is_older(folder, 60)) {
            let _ = fs::remove_dir_all(folder);
        }
    }
}

const FOLDER: &str = "lyn-run-";

fn is_older(file: &Path, seconds: u64) -> bool {
    age(file).is_some_and(|a| a > Duration::from_secs(seconds))
}

/// Whether the server that made this file is gone. Where there are no locks nobody can tell, so it has a day.
fn is_left(file: &Path) -> bool {
    if !lock::THERE {
        return is_older(file, 86_400);
    }
    File::open(file).is_ok_and(|f| lock::is_free(&f) && (f.metadata().is_ok_and(|m| m.len() > 0) || is_older(file, 60)))
}

/// A run that may go on after its answer.
struct Going {
    child: Child,
    files: Files,
    turn: Option<Turn>,
}

impl Going {
    fn is_over(&mut self) -> Option<ExitStatus> {
        self.child.try_wait().ok().flatten()
    }

    fn answer(&self) -> Option<Json> {
        Json::parse(&fs::read_to_string(&self.files.file).ok()?).ok().filter(|j| j.get("status").is_some())
    }
}

pub(crate) fn answer(status: &str, ms: Option<f64>, error: Option<String>) -> Json {
    Json::from_pairs([
        ("ok", Json::Bool(matches!(status, "ran" | "running"))),
        ("status", Json::from(status)),
        ("durationMs", ms.map_or(Json::Null, |n| Json::Float(hundredths(n)))),
        ("error", error.map_or(Json::Null, Json::from)),
    ])
}

fn failed(error: &str) -> Json {
    answer("failed", None, Some(reason(error, "The task failed")))
}

fn of(ended: Option<Ended>) -> Json {
    match ended {
        None => answer("skipped", None, Some(SKIPPED.into())),
        Some(Ended { result: Ok(()), ms }) => answer("ran", ms, None),
        Some(Ended { result: Err(e), ms }) => answer("failed", ms, Some(reason(&e, "The task failed"))),
    }
}

/// How a process ended that gave no answer.
fn how(status: ExitStatus) -> String {
    #[cfg(unix)]
    if let Some(n) = std::os::unix::process::ExitStatusExt::signal(&status) {
        return format!("The task ended its process (signal {n})");
    }
    format!("The task ended its process (exit code {})", status.code().unwrap_or(1))
}

impl TaskRuns {
    pub fn new(schedule: Scheduler, store: ActivityStore, program: Option<(PathBuf, PathBuf)>) -> Self {
        Self { schedule, store, program, wait: Duration::from_secs(30), temp: std::env::temp_dir(), busy: Default::default() }
    }

    /// Runs the task once, now. None: no task has this id.
    pub fn run(&self, id: &str) -> Option<Json> {
        let i = position(&self.schedule, id)?;
        let key = self.keys().swap_remove(i);
        if !self.busy.lock().held().insert(key.clone()) {
            return Some(of(None));
        }
        let turn = Turn(self.busy.clone(), key);
        let owner = match crate::crypto::random_hex(16) {
            Ok(o) => o,
            Err(e) => return Some(failed(&e.to_string())),
        };
        Some(match &self.program {
            Some((program, dir)) => self.in_a_process(program, dir, i, id, owner, turn).unwrap_or_else(|e| failed(&format!("The app's program doesn't start: {e}"))),
            None => self.in_a_thread(i, owner, turn),
        })
    }

    fn keys(&self) -> Vec<String> {
        task_keys(self.schedule.tasks().iter().map(|t| t.name.as_str()))
    }

    /// The keys of the tasks that Run now of this process runs.
    pub fn busy(&self) -> BTreeSet<String> {
        self.busy.lock().held().clone()
    }

    fn in_a_thread(&self, i: usize, owner: String, turn: Turn) -> Json {
        let (tx, rx) = std::sync::mpsc::channel();
        let schedule = self.schedule.clone();
        std::thread::spawn(move || {
            let a = of(schedule.run_now(i, &owner, None));
            drop(turn); // (first, so that whoever has the answer can run it again)
            let _ = tx.send(a);
        });
        match rx.recv_timeout(self.wait) {
            Ok(a) => a,
            Err(std::sync::mpsc::RecvTimeoutError::Timeout) => answer("running", None, None),
            Err(_) => failed(""),
        }
    }

    fn in_a_process(&self, program: &Path, dir: &Path, i: usize, id: &str, owner: String, turn: Turn) -> std::io::Result<Json> {
        let (at, folder) = match self.store.runs_folder() {
            Some(d) => (d, None),
            None => {
                let d = self.temp.join(format!("{FOLDER}{}", crate::crypto::random_hex(12)?));
                if !lock::private_folder(&d) {
                    return Err(std::io::Error::other("there is no folder for its answer"));
                }
                (d.clone(), Some(d))
            }
        };
        let files = Files::new(at.join(format!("{owner}.answer")), folder)?;
        let lock = at.join(format!("{}.lock", turn.1));
        // (its output goes where the server's does: to its log)
        let child = Command::new(program).args(["schedule:run", "--studio"]).arg(&files.file).current_dir(dir).stdin(Stdio::piped()).spawn()?;
        let mut going = Going { child, files, turn: Some(turn) };
        if let Some(mut pipe) = going.child.stdin.take() {
            let what = Json::from_pairs([("id", Json::from(id)), ("owner", Json::from(owner.as_str())), ("lock", Json::from(lock.to_string_lossy().into_owned()))]);
            let _ = pipe.write_all(what.to_json_string().as_bytes()); // (when it is gone already, the end below says why)
        }
        let until = Instant::now() + self.wait;
        loop {
            // (asked first: an answer that is written just before the end is still seen)
            let over = going.is_over();
            if let Some(a) = going.answer() {
                // (that was the last thing it did, and its locks are given back: the task can run again at once)
                going.turn = None;
                self.wait_on(going, i, owner);
                return Ok(a);
            }
            if let Some(status) = over {
                self.schedule.forget(i, &owner);
                return Ok(failed(&how(status)));
            }
            if Instant::now() >= until {
                self.wait_on(going, i, owner);
                return Ok(answer("running", None, None));
            }
            std::thread::sleep(Duration::from_millis(10));
        }
    }

    /// Takes the end of a process that goes on, so that its task can run again.
    fn wait_on(&self, mut going: Going, i: usize, owner: String) {
        if going.is_over().is_some() {
            return self.schedule.forget(i, &owner);
        }
        let schedule = self.schedule.clone();
        std::thread::spawn(move || {
            let _ = going.child.wait();
            schedule.forget(i, &owner);
            drop(going);
        });
    }
}

/// Where the task with this id is: `0:clean-up`. None when the task there has another name by now.
fn position(schedule: &Scheduler, id: &str) -> Option<usize> {
    let (n, name) = id.split_once(':')?;
    let i: usize = n.parse().ok()?;
    (n == i.to_string() && schedule.tasks().get(i)?.name == name).then_some(i)
}

/// The other end: `schedule:run --studio <file>`. `schedule` is the app's, or why it doesn't start.
pub(crate) fn run_for_studio(schedule: Result<Scheduler, String>, file: &Path) -> bool {
    // (into the file that is there: when it is gone, nobody waits for an answer. Half of one isn't JSON yet)
    let done = |a: Json| File::options().append(true).open(file).and_then(|mut f| f.write_all(a.to_json_string().as_bytes())).is_ok();
    let schedule = match schedule {
        Ok(s) => s,
        Err(e) => return done(failed(&format!("The app doesn't start: {e}"))),
    };
    let mut text = String::new();
    let _ = std::io::Read::read_to_string(&mut std::io::stdin(), &mut text);
    let what = Json::parse(&text).unwrap_or(Json::Null);
    let given = |k: &str| what.get(k).and_then(Json::as_str).unwrap_or_default().to_string();
    let Some(i) = position(&schedule, &given("id")) else { return done(failed("The app has no such task any more")) };
    // A Run now of a server that has been restarted since may still go on
    let Ok(lock) = lock::lock_file(Path::new(&given("lock"))) else { return done(failed("There is no file to lock")) };
    if !lock::alone(&lock) {
        return done(of(None));
    }
    done(of(schedule.run_now(i, &given("owner"), Some(lock))))
}

#[cfg(all(test, unix))]
mod tests {
    use super::*;
    use crate::temp::Temp;
    use std::sync::mpsc;

    fn runs(tasks: Scheduler) -> (Temp, TaskRuns) {
        let dir = Temp::new("lyn runs é");
        let store = ActivityStore::new(dir.clone());
        (dir, TaskRuns::new(tasks, store, None))
    }

    fn short(j: Option<Json>) -> (String, bool, Option<String>) {
        let j = j.unwrap();
        (j["status"].as_str().unwrap().into(), j["ok"].as_bool().unwrap(), j["error"].as_str().map(str::to_string))
    }

    #[test]
    fn in_a_thread_of_the_server() {
        let s = Scheduler::new();
        let (go, hold) = mpsc::channel::<()>();
        let (started, began) = mpsc::channel::<()>();
        let hold = Mutex::new(hold);
        s.every_minute("waits", move || {
            started.send(()).unwrap();
            hold.lock().unwrap().recv().map_err(|e| e.to_string())
        });
        s.every_minute("a:b é", || Ok(()));
        s.every_minute("throws", || panic!("with redis://app:S3cr/et@1@host"));
        s.every_minute("silent", || Err(String::new()));
        let (_dir, mut r) = runs(s);
        for id in ["", "0", "waits", "1:waits", "00:waits", "+0:waits", "9:waits", "-1:waits", "0:waits ", "99999999999999999999:waits"] {
            assert!(r.run(id).is_none(), "{id}");
        }
        for _ in 0..200 {
            assert_eq!(short(r.run("1:a:b é")), ("ran".into(), true, None), "at once after the one before");
        }
        assert_eq!(short(r.run("2:throws")), ("failed".into(), false, Some("it panicked: with redis://••••••••@host".into())));
        assert_eq!(short(r.run("2:throws")).0, "failed", "it isn't taken for running");
        assert_eq!(short(r.run("3:silent")), ("failed".into(), false, Some("The task failed".into())));

        // Twice at once: one runs, and one is skipped. Another task isn't
        let twin = r.clone();
        let first = std::thread::spawn(move || short(twin.run("0:waits")));
        began.recv().unwrap();
        assert_eq!(short(r.run("0:waits")), ("skipped".into(), false, Some(SKIPPED.into())));
        assert_eq!(short(r.run("1:a:b é")).0, "ran");
        go.send(()).unwrap();
        assert_eq!(first.join().unwrap().0, "ran");

        // Longer than the wait: it goes on, and is still one
        r.wait = Duration::from_millis(30);
        assert_eq!(short(r.run("0:waits")), ("running".into(), true, None));
        assert_eq!(short(r.run("0:waits")).0, "skipped");
        go.send(()).unwrap();
        while !r.busy.lock().unwrap().is_empty() {
            std::thread::sleep(Duration::from_millis(5));
        }
        go.send(()).unwrap();
        r.wait = Duration::from_secs(20);
        assert_eq!(short(r.run("0:waits")).0, "ran");
    }

    /// A program of each kind in the place of the app's, which `tests/parity.rs` runs for real.
    #[test]
    fn in_a_process_that_may_do_anything() {
        let s = Scheduler::new();
        s.every_minute("t", || Ok(()));
        let (dir, mut r) = runs(s);
        let program = |text: &str| {
            use std::os::unix::fs::PermissionsExt;
            let p = dir.join(format!("p{}", crate::crypto::random_hex(4).unwrap()));
            fs::write(&p, format!("#!/bin/sh\n{text}\n")).unwrap();
            fs::set_permissions(&p, fs::Permissions::from_mode(0o755)).unwrap();
            Some((p, dir.clone()))
        };
        let folder = dir.join("studio/runs");
        let left = || fs::read_dir(&folder).map_or(0, |d| d.flatten().filter(|e| !e.file_name().to_string_lossy().ends_with(".lock")).count());
        let settled = |r: &TaskRuns| {
            while !r.busy.lock().unwrap().is_empty() || left() > 0 {
                std::thread::sleep(Duration::from_millis(5));
            }
        };
        // It gets what to run by its input, and answers into the file
        r.program = program(r#"[ "$1 $2" = "schedule:run --studio" ] && printf '{"ok":true,"status":"ran","durationMs":1.5,"error":%s}' "\"$(cat | tr -d '"' | cut -c1-6)\"" > "$3""#);
        let got = r.run("0:t").unwrap();
        assert_eq!(got.to_json_string(), r#"{"ok":true,"status":"ran","durationMs":1.5,"error":"{id:0:"}"#);
        settled(&r);
        for (text, error) in [
            ("exit 0", "The task ended its process (exit code 0)"),
            ("exit 3", "The task ended its process (exit code 3)"),
            ("kill -ABRT $$", "The task ended its process (signal 6)"),
            // The files are gone that it was to write to
            ("rm -rf studio; exit 1", "The task ended its process (exit code 1)"),
        ] {
            r.program = program(text);
            assert_eq!(short(r.run("0:t")), ("failed".into(), false, Some(error.into())), "{text}");
            settled(&r);
        }
        // One that has answered and takes its time to end: its task is free
        r.program = program(r#"printf '{"ok":true,"status":"ran"}' > "$3"; sleep 2"#);
        let start = Instant::now();
        assert_eq!((short(r.run("0:t")).0, short(r.run("0:t")).0, r.busy()), ("ran".into(), "ran".into(), BTreeSet::new()));
        assert!(start.elapsed() < Duration::from_millis(1900) || left() == 0);
        settled(&r);
        // One that goes on after the wait
        r.wait = Duration::from_millis(50);
        r.program = program("sleep 0.5");
        assert_eq!(short(r.run("0:t")).0, "running");
        assert_eq!(short(r.run("0:t")).0, "skipped");
        settled(&r);
        // No program, and no folder for the files: another one is used, which is gone after each run with all that is in it
        fs::remove_dir_all(dir.join("studio")).unwrap();
        fs::write(dir.join("studio"), "a file").unwrap();
        r.temp = dir.join("temp é");
        r.program = program(r#"cat > /dev/null; printf 1 > "${3%/*}/its.lock"; printf '{"status":"ran"}' > "$3""#);
        r.wait = Duration::from_secs(20);
        assert_eq!(r.run("0:t").unwrap()["status"].as_str(), Some("ran"));
        r.program = Some((dir.join("nowhere"), dir.clone()));
        let (status, _, error) = short(r.run("0:t"));
        assert!(status == "failed" && error.as_ref().is_some_and(|e| e.starts_with("The app's program doesn't start: ")), "{status} {error:?}");
        while !r.busy.lock().unwrap().is_empty() {
            std::thread::sleep(Duration::from_millis(5));
        }
        // (the folder of the first of the two goes when its process has ended, which is after its answer)
        let until = Instant::now() + Duration::from_secs(20);
        while fs::read_dir(&r.temp).unwrap().count() > 0 {
            assert!(Instant::now() < until, "the folders are gone");
            std::thread::sleep(Duration::from_millis(5));
        }
        // Nor is there one
        fs::remove_dir(&r.temp).unwrap();
        fs::write(&r.temp, "a file").unwrap();
        assert_eq!(short(r.run("0:t")), ("failed".into(), false, Some("The app's program doesn't start: there is no folder for its answer".into())));
    }

    #[test]
    fn the_other_end() {
        let dir = Temp::new("lyn answers");
        let file = dir.join("a.answer");
        assert!(!run_for_studio(Err("x".into()), &file) && !file.exists(), "nobody waits for it");
        let files = Files::new(file.clone(), None).unwrap();
        assert!(run_for_studio(Err("no database at redis://a:b@h".into()), &file));
        assert_eq!(fs::read_to_string(&file).unwrap(), r#" {"ok":false,"status":"failed","durationMs":null,"error":"The app doesn't start: no database at redis://••••••••@h"}"#);
        drop(files);
        assert!(!file.exists());
    }

    #[test]
    fn what_a_server_left_that_died() {
        let dir = Temp::new("lyn left é");
        let (store, temp) = (ActivityStore::new(dir.join("cache")), dir.join("temp é"));
        let names = |d: &Path| files(d, "").iter().map(|f| f.file_name().unwrap().to_string_lossy().into_owned()).collect::<Vec<_>>();
        let old = |f: &Path| File::open(f).unwrap().set_modified(std::time::SystemTime::now() - Duration::from_secs(61)).unwrap();
        let runs = store.runs_folder().unwrap();
        let waits = Files::new(runs.join("a.answer"), None).unwrap();
        for (name, text, is_old) in [("b.answer", " ", false), ("c.answer", r#" {"status":"ran"}"#, true), ("d.answer", "", true), ("e.answer", "", false), ("f.lock", "", true), ("g.run", "1", true)] {
            fs::write(runs.join(name), text).unwrap();
            if is_old {
                old(&runs.join(name));
            }
        }
        old(&runs.join("a.answer"));
        tidy(&store, &temp);
        assert_eq!(names(&runs), ["a.answer", "e.answer", "f.lock", "g.run"], "what somebody waits for, or is about to lock");
        drop(waits);

        // The folders that runs made themselves
        fs::remove_dir_all(dir.join("cache/studio")).unwrap();
        fs::write(dir.join("cache/studio"), "a file").unwrap();
        let folder = |n: &str| {
            let d = temp.join(format!("{FOLDER}{}", n.repeat(24 / n.len())));
            fs::create_dir_all(&d).unwrap();
            d
        };
        let waits = Files::new(folder("a").join("x.answer"), Some(folder("a"))).unwrap();
        fs::write(folder("b").join("x.answer"), " ").unwrap();
        fs::write(folder("b").join("x.lock"), "").unwrap();
        old(&folder("c")); // (empty, and long so)
        folder("d");
        folder("go"); // not one of these names
        fs::create_dir(temp.join("lyn-run-abc")).unwrap();
        fs::write(temp.join(format!("{FOLDER}{}", "e".repeat(24))), "a file").unwrap();
        std::os::unix::fs::symlink(&runs, temp.join(format!("{FOLDER}{}", "f".repeat(24)))).unwrap();
        tidy(&store, &temp);
        let one = |n: &str| format!("{FOLDER}{}", n.repeat(24 / n.len()));
        assert_eq!(names(&temp), [one("a"), "lyn-run-abc".into(), one("d"), one("e"), one("f"), one("go")]);
        drop(waits);
        assert!(!folder("d").join("x").exists() && names(&temp).len() == 5);
    }
}
