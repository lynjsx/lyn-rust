//! Run now, on Studio's Schedules page. A task may call `exit`, crash, or panic in a build with `panic = "abort"`, and none
//! of that may end the server: it runs in a process of its own, `schedule:run` of the app's own program. What to run goes
//! to it through a pipe, which keeps it until it is read, however long the app takes to start; it writes its answer into a
//! file that Studio made. In a program written by hand, which has no such command, it runs in a thread of the server.

use std::collections::BTreeSet;
use std::fs;
use std::io::Write;
use std::path::{Path, PathBuf};
use std::process::{Child, Command, ExitStatus, Stdio};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use super::activity::{ActivityStore, hundredths, reason, task_keys};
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

/// The file for the answer, and the folder made for it when the store has none. They are gone with the run, also with one
/// that doesn't start.
struct Files {
    file: PathBuf,
    folder: Option<PathBuf>,
}

impl Drop for Files {
    fn drop(&mut self) {
        let _ = fs::remove_file(&self.file);
        if let Some(f) = &self.folder {
            let _ = fs::remove_dir_all(f); // (its lock is in there too)
        }
    }
}

/// A run that may go on after its answer.
struct Going {
    child: Child,
    files: Files,
    _turn: Turn,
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

    fn in_a_thread(&self, i: usize, owner: String, turn: Turn) -> Json {
        let (tx, rx) = std::sync::mpsc::channel();
        let schedule = self.schedule.clone();
        std::thread::spawn(move || {
            let _turn = turn;
            let _ = tx.send(of(schedule.run_now(i, &owner)));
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
                let d = self.temp.join(format!("lyn-run-{}", crate::crypto::random_hex(12)?));
                if !lock::private_folder(&d) {
                    return Err(std::io::Error::other("there is no folder for its answer"));
                }
                (d.clone(), Some(d))
            }
        };
        let files = Files { file: at.join(format!("{owner}.answer")), folder };
        lock::new_file(&files.file)?;
        // (its output goes where the server's does: to its log)
        let child = Command::new(program).args(["schedule:run", "--studio"]).arg(&files.file).current_dir(dir).stdin(Stdio::piped()).spawn()?;
        let mut going = Going { child, files, _turn: turn };
        if let Some(mut pipe) = going.child.stdin.take() {
            let lock = at.join(format!("{}.lock", going._turn.1));
            let what = Json::from_pairs([("id", Json::from(id)), ("owner", Json::from(owner.as_str())), ("lock", Json::from(lock.to_string_lossy().into_owned()))]);
            let _ = pipe.write_all(what.to_json_string().as_bytes()); // (when it is gone already, the end below says why)
        }
        let until = Instant::now() + self.wait;
        loop {
            // (asked first: an answer that is written just before the end is still seen)
            let over = going.is_over();
            if let Some(a) = going.answer() {
                // (that was the last thing it did: the task can run again at once)
                let soon = Instant::now() + Duration::from_secs(1);
                while going.is_over().is_none() && Instant::now() < soon {
                    std::thread::sleep(Duration::from_millis(2));
                }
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
    let done = |a: Json| {
        // (only as long as somebody waits for it, and not half of it)
        let new = file.with_extension("new");
        let written = file.exists() && lock::new_file(&new).and_then(|mut f| f.write_all(a.to_json_string().as_bytes())).and_then(|_| fs::rename(&new, file)).is_ok();
        if !written {
            let _ = fs::remove_file(&new);
        }
        written
    };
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
    done(of(schedule.run_now(i, &given("owner"))))
}

#[cfg(all(test, unix))]
mod tests {
    use super::*;
    use std::sync::mpsc;

    fn runs(tasks: Scheduler) -> (PathBuf, TaskRuns) {
        let dir = std::env::temp_dir().join(format!("lyn runs é {}", crate::crypto::random_hex(6).unwrap()));
        fs::create_dir_all(&dir).unwrap();
        (dir.clone(), TaskRuns::new(tasks, ActivityStore::new(dir), None))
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
        let (dir, mut r) = runs(s);
        for id in ["", "0", "waits", "1:waits", "00:waits", "+0:waits", "9:waits", "-1:waits", "0:waits ", "99999999999999999999:waits"] {
            assert!(r.run(id).is_none(), "{id}");
        }
        assert_eq!(short(r.run("1:a:b é")), ("ran".into(), true, None));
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
        fs::remove_dir_all(&dir).unwrap();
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
        // One that goes on after the wait. What it started may go on longer
        r.program = program("cat > /dev/null; sleep 1; sleep 30 >/dev/null 2>&1 &");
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
        assert_eq!(fs::read_dir(&r.temp).unwrap().count(), 0);
        // Nor is there one
        fs::remove_dir(&r.temp).unwrap();
        fs::write(&r.temp, "a file").unwrap();
        assert_eq!(short(r.run("0:t")), ("failed".into(), false, Some("The app's program doesn't start: there is no folder for its answer".into())));
        fs::remove_dir_all(&dir).unwrap();
    }

    #[test]
    fn the_other_end() {
        let dir = std::env::temp_dir().join(format!("lyn answers {}", crate::crypto::random_hex(6).unwrap()));
        fs::create_dir_all(&dir).unwrap();
        let file = dir.join("a.answer");
        assert!(!run_for_studio(Err("x".into()), &file) && !file.exists(), "nobody waits for it");
        fs::write(&file, "").unwrap();
        assert!(run_for_studio(Err("no database at redis://a:b@h".into()), &file));
        assert_eq!(fs::read_to_string(&file).unwrap(), r#"{"ok":false,"status":"failed","durationMs":null,"error":"The app doesn't start: no database at redis://••••••••@h"}"#);
        fs::remove_dir_all(&dir).unwrap();
    }
}
