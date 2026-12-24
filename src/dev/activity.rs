//! What Studio keeps itself so that its Activity pages have something to show: the last mails, and the last run of each
//! scheduled task. In files in the cache folder (`.lyn-cache/studio`), because mail is mostly sent by `lynrs queue:work` and
//! tasks run in `lynrs schedule:work`, which are other processes than the server, and that is a new one after each save.
//!
//! Mails hold links to sign in with and people's addresses, so nothing is kept unless all of this is so:
//!
//! - it isn't production;
//! - `on.json` says so, for this machine and a time that isn't over. The server writes it when it starts, and each request
//!   that Studio answers makes it last 24 hours from then. A process without `APP_ENV` can't tell where it is, and a folder
//!   copied to a server would go on collecting mail there;
//! - the process is the app's server or one of its commands (`keep_in`), not a test run.
//!
//! Keeping never changes what the app does: every failure here is silent, and no lock is waited for longer than half a second.

use std::collections::BTreeMap;
use std::fs::{self, File};
use std::io::Write;
use std::path::{Path, PathBuf};
use std::sync::RwLock;
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

use super::{lock, mask};
use crate::compiler::cache_folder::matches;
use crate::http::middleware::now_unix;
use crate::json::Json;
use crate::mail::Message;
use crate::sync::Held;

const SECONDS: u64 = 86_400;
const MAILS: usize = 50;
const MAIL_BYTES: u64 = 8 * 1024 * 1024;
const BODY_BYTES: usize = 256 * 1024;
const CHARACTERS: usize = 1000;
const ITEMS: usize = 100;
/// Why a run failed whose process is gone.
/// How long the end of a run waits for the list: enough on a busy computer
const LOCK_WAIT: Duration = Duration::from_millis(500);
const DIED: &str = "The task's process ended before it finished";

/// The store of this process, when it is one that keeps.
static KEEP: RwLock<Option<ActivityStore>> = RwLock::new(None);

/// From now on this process keeps mails and runs in the project's cache folder, as long as `keeping` finds that it may.
pub(crate) fn keep_in(store: Option<ActivityStore>) {
    *KEEP.write().held() = store;
}

/// Whether this process is one that keeps, when Studio is in use.
pub(crate) fn is_keeping() -> bool {
    KEEP.read().held().is_some()
}

/// The store of this process, or None when it keeps nothing (which includes: any more).
pub(crate) fn keeping() -> Option<ActivityStore> {
    let store = KEEP.read().held().clone()?;
    store.may_keep().then_some(store)
}

#[derive(Clone, Debug)]
pub(crate) struct ActivityStore {
    dir: PathBuf,
}

/// A run that goes on: its file is locked by this process, so a run that never ends isn't taken for one that goes on.
pub(crate) struct Run {
    lock: File,
    file: PathBuf,
    task: String,
    at: String,
}

/// How a run ended.
#[derive(Clone, Debug, PartialEq)]
pub(crate) struct Last {
    at: String,
    pub status: String,
    pub duration_ms: Option<f64>,
    pub error: Option<String>,
}

impl Last {
    pub fn started_at(&self) -> i64 {
        self.at.get(..16).and_then(|t| t.parse::<i64>().ok()).unwrap_or(0) / 1_000_000
    }

    fn to_json(&self) -> Json {
        Json::from_pairs([
            ("at", Json::from(self.at.as_str())), ("status", Json::from(self.status.as_str())), ("durationMs", self.duration_ms.map_or(Json::Null, Json::Float)), ("error", self.error.as_deref().map_or(Json::Null, Json::from)),
        ])
    }

    /// None for what this version didn't write.
    fn from_json(j: &Json) -> Option<Self> {
        let at = j.get("at")?.as_str()?;
        let status = j.get("status")?.as_str().filter(|s| matches!(*s, "ran" | "failed"))?;
        let duration_ms = match j.get("durationMs")? {
            Json::Null => None,
            n => Some(n.as_f64()?),
        };
        let error = match j.get("error")? {
            Json::Null => None,
            e => Some(e.as_str()?.to_string()),
        };
        (stamp_of(at)? == at).then(|| Self { at: at.into(), status: status.into(), duration_ms, error })
    }
}

/// What is known of a task's runs.
#[derive(Clone, Debug, Default, PartialEq)]
pub(crate) struct Runs {
    pub running: bool,
    pub last: Option<Last>,
}

impl ActivityStore {
    /// In the cache folder of a project.
    pub fn new(cache: impl Into<PathBuf>) -> Self {
        Self { dir: cache.into().join("studio") }
    }

    /// Whether it says that Studio is in use here.
    fn may_keep(&self) -> bool {
        let Some(on) = json(&self.dir.join("on.json")) else { return false };
        let Some(until) = on.get("until").and_then(Json::as_i64) else { return false };
        if until <= now_unix() as i64 {
            self.clear_mails(); // nobody looks at them any more
            return false;
        }
        on.get("machine").and_then(Json::as_str) == Some(lock::machine().as_str()) && lock::private_folder(&self.dir)
    }

    /// Says that Studio is in use here, for the next 24 hours.
    pub fn renew(&self) {
        let file = self.dir.join("on.json");
        let (machine, until) = (lock::machine(), (now_unix() + SECONDS) as i64);
        let is_new = json(&file).is_some_and(|on| on.get("machine").and_then(Json::as_str) == Some(machine.as_str()) && on.get("until").and_then(Json::as_i64).is_some_and(|u| (u - until).abs() < 60));
        // (a page of Studio makes several requests)
        if !is_new && lock::private_folder(&self.dir) {
            write(&file, &Json::from_pairs([("machine", Json::from(machine)), ("until", Json::Int(until))]));
        }
    }

    /// A folder of the store that only this user can open. None when there can't be one.
    fn folder(&self, name: &str) -> Option<PathBuf> {
        let dir = self.dir.join(name);
        (lock::private_folder(&self.dir) && lock::private_folder(&dir)).then_some(dir)
    }

    /// The folder where Run now leaves what it needs.
    pub fn runs_folder(&self) -> Option<PathBuf> {
        self.folder("runs")
    }

    // --- mails ---------------------------------------------------------------------------------------------------------

    /// Keeps a message that the mailer handed to its transport. `status`: `sent`, `logged` or `failed`.
    pub fn add_mail(&self, m: &Message, transport: &str, status: &str, at: SystemTime, error: Option<&str>, headers: &[(String, String)]) {
        let Some(dir) = self.folder("mail") else { return };
        // (4 bytes at most for each character)
        let short = |t: &str| Json::from(mask::cut(&mask::start(t, 4 * CHARACTERS).0, CHARACTERS).into_owned());
        let list = |l: &[String]| Json::Array(l.iter().take(ITEMS).map(|a| short(a)).collect());
        let mut was_cut = false;
        let mut body = |t: &Option<String>| match t.as_deref().filter(|t| !t.is_empty()) {
            None => Json::Null,
            Some(t) => {
                let (start, cut) = mask::start(t, BODY_BYTES);
                was_cut |= cut;
                Json::from(start.into_owned())
            }
        };
        let (text, html) = (body(&m.text), body(&m.html));
        let mail = Json::from_pairs([
            ("sentAt", Json::Int(at.duration_since(UNIX_EPOCH).map_or(0, |d| d.as_secs() as i64))),
            ("from", short(&m.from)),
            ("replyTo", m.reply_to.as_deref().map_or(Json::Null, short)),
            ("to", list(&m.to)),
            ("cc", list(&m.cc)),
            ("bcc", list(&m.bcc)),
            ("recipients", Json::from(m.to.len() + m.cc.len() + m.bcc.len())),
            ("subject", short(&m.subject)),
            ("transport", Json::from(transport)),
            ("status", Json::from(status)),
            ("error", error.map_or(Json::Null, |e| Json::from(reason(e, "The mail wasn't sent")))),
            ("text", text),
            ("html", html),
            ("cut", Json::Bool(was_cut)),
            ("headers", Json::Array(headers.iter().take(ITEMS).map(|(k, v)| Json::from_pairs([("name", short(k)), ("value", short(v))])).collect())),
            ("attachments", Json::Array(m.attachments.iter().take(ITEMS).map(|a| Json::from_pairs([("name", short(&a.filename)), ("type", short(&a.content_type)), ("bytes", Json::from(a.bytes.len()))])).collect())),
        ]);
        if let Some(name) = stamp(at) {
            write(&dir.join(format!("{name}.json")), &mail);
        }
        self.prune_mails();
    }

    /// The kept mails with their ids, newest first, after those that are too old are gone.
    pub fn mails(&self) -> Vec<(String, Json)> {
        self.prune_mails().iter().filter_map(|file| Some((file.file_stem()?.to_str()?.to_string(), json(file).filter(is_mail)?))).collect()
    }

    pub fn clear_mails(&self) {
        for file in files(&self.dir.join("mail"), "").iter().filter(|f| is_ours(f)) {
            let _ = fs::remove_file(file);
        }
    }

    /// The files that stay, newest first.
    pub fn prune_mails(&self) -> Vec<PathBuf> {
        let dir = self.dir.join("mail");
        for file in files(&dir, ".tmp").into_iter().filter(|f| is_ours(f)) {
            // (of a process that died while it wrote)
            if age(&file).is_some_and(|a| a > Duration::from_secs(60)) {
                let _ = fs::remove_file(file);
            }
        }
        let oldest = format!("{:016}", micros(SystemTime::now()).saturating_sub(u128::from(SECONDS) * 1_000_000));
        let (mut keep, mut bytes) = (Vec::new(), 0);
        for file in files(&dir, ".json").into_iter().filter(|f| is_ours(f)).rev() {
            bytes += fs::metadata(&file).map_or(0, |m| m.len());
            if keep.len() >= MAILS || bytes > MAIL_BYTES || file.file_name().is_none_or(|n| *n.to_string_lossy() < *oldest) {
                let _ = fs::remove_file(&file);
            } else {
                keep.push(file);
            }
        }
        keep
    }

    // --- runs ----------------------------------------------------------------------------------------------------------

    /// Notes that a task starts. What it gives goes to `run_ended`.
    pub fn run_started(&self, task: &str) -> Option<Run> {
        if !lock::THERE {
            return None;
        }
        let at = stamp(SystemTime::now())?;
        let file = self.folder("runs")?.join(format!("{at}-{task}.run"));
        let mut lock = lock::new_file(&file).ok()?;
        // (empty: not locked yet)
        if !lock::wait(&lock) || lock.write_all(b"1").is_err() {
            let _ = fs::remove_file(&file);
            return None;
        }
        Some(Run { lock, file, task: task.into(), at })
    }

    /// Notes how a run ended. `tasks`: the keys of all tasks there are; others are forgotten.
    pub fn run_ended(&self, run: Run, duration_ms: Option<f64>, error: Option<&str>, tasks: &[String]) {
        let last = Last { at: run.at, status: if error.is_some() { "failed" } else { "ran" }.into(), duration_ms: duration_ms.map(hundredths), error: error.map(|e| reason(e, "The task failed")) };
        self.remember(BTreeMap::from([(run.task, last)]), tasks);
        drop(run.lock);
        let _ = fs::remove_file(run.file);
    }

    /// What is known of each task's runs, by its key.
    pub fn runs(&self) -> BTreeMap<String, Runs> {
        let (going, dead, _) = self.marks();
        let mut out: BTreeMap<String, Runs> = newest(self.last_runs(), dead).into_iter().map(|(task, last)| (task, Runs { running: false, last: Some(last) })).collect();
        for task in going {
            out.entry(task).or_default().running = true;
        }
        out
    }

    fn remember(&self, runs: BTreeMap<String, Last>, tasks: &[String]) {
        let Ok(file) = lock::lock_file(&self.dir.join("schedule.lock")) else { return };
        let begun = Instant::now();
        while !lock::alone(&file) {
            if begun.elapsed() >= LOCK_WAIT {
                return; // the task isn't held up for longer
            }
            std::thread::sleep(Duration::from_millis(5));
        }
        let (_, dead, files) = self.marks();
        let all = newest(newest(self.last_runs(), dead), runs);
        write(&self.dir.join("schedule.json"), &Json::from_pairs(all.iter().filter(|(k, _)| tasks.contains(k)).map(|(k, r)| (k.as_str(), r.to_json()))));
        files.iter().for_each(|f| drop(fs::remove_file(f)));
    }

    fn last_runs(&self) -> BTreeMap<String, Last> {
        json(&self.dir.join("schedule.json")).as_ref().and_then(Json::as_object).unwrap_or_default().iter().filter_map(|(k, v)| Some((k.clone(), Last::from_json(v)?))).collect()
    }

    /// The runs that have a file: the tasks whose process still holds it, the last run of those whose process is gone, and
    /// the files of these.
    fn marks(&self) -> (Vec<String>, BTreeMap<String, Last>, Vec<PathBuf>) {
        let (mut going, mut dead, mut gone) = (Vec::new(), BTreeMap::new(), Vec::new());
        for path in files(&self.dir.join("runs"), ".run") {
            let name = path.file_name().unwrap_or_default().to_string_lossy().into_owned();
            let Some((at, task)) = stamp_of(&name).map(|at| (at.to_string(), name[at.len()..].trim_start_matches('-').trim_end_matches(".run").to_string())) else { continue };
            let Ok(file) = File::open(&path) else { continue }; // it ended just now
            if !lock::is_free(&file) {
                going.push(task);
            } else if file.metadata().is_ok_and(|m| m.len() > 0) && path.exists() {
                // (not one that is about to be locked)
                dead = newest(dead, BTreeMap::from([(task, Last { at, status: "failed".into(), duration_ms: None, error: Some(DIED.into()) })]));
                gone.push(path);
            }
        }
        (going, dead, gone)
    }
}

/// A key for each task that stays the same when another one is added or moved: its name, and which one of that name.
pub(crate) fn task_keys<'a>(names: impl Iterator<Item = &'a str>) -> Vec<String> {
    let mut seen: BTreeMap<&str, usize> = BTreeMap::new();
    names.map(|name| {
        let n = seen.entry(name).or_default();
        *n += 1;
        crate::crypto::sha256_hex(format!("{name}\n{n}").as_bytes())[..40].to_string()
    }).collect()
}

/// Why something failed, for Studio: its message without secrets, or `or` when it has none.
pub(crate) fn reason(error: &str, or: &str) -> String {
    let m = mask::message(error);
    if m.trim().is_empty() { or.into() } else { m }
}

pub(crate) fn hundredths(n: f64) -> f64 {
    (n * 100.0).round() / 100.0
}

/// Of each task the run that started last.
fn newest(mut runs: BTreeMap<String, Last>, others: BTreeMap<String, Last>) -> BTreeMap<String, Last> {
    for (task, run) in others {
        if runs.get(&task).is_none_or(|r| run.at > r.at) {
            runs.insert(task, run);
        }
    }
    runs
}

/// Whether this is a mail as `add_mail` writes one.
fn is_mail(m: &Json) -> bool {
    let is = |k: &str, f: &dyn Fn(&Json) -> bool| m.get(k).is_some_and(f);
    let (text, number, list) = (|j: &Json| j.as_str().is_some(), |j: &Json| matches!(j, Json::Int(_)), |j: &Json| j.as_array().is_some());
    ["subject", "transport", "status"].iter().all(|k| is(k, &text))
        && ["from", "replyTo", "error", "text", "html"].iter().all(|k| is(k, &|j| j.is_null() || text(j)))
        && ["to", "cc", "bcc", "headers", "attachments"].iter().all(|k| is(k, &list))
        && ["sentAt", "recipients"].iter().all(|k| is(k, &number))
        && is("cut", &|j| j.as_bool().is_some())
}

fn micros(at: SystemTime) -> u128 {
    at.duration_since(UNIX_EPOCH).map_or(0, |d| d.as_micros())
}

/// A name that sorts by time: 16 digits of microseconds, and something that no other has.
fn stamp(at: SystemTime) -> Option<String> {
    Some(format!("{:016}-{}", micros(at), crate::crypto::random_hex(4).ok()?))
}

/// The stamp that a name begins with.
fn stamp_of(name: &str) -> Option<&str> {
    let is = |t: &str, f: fn(&u8) -> bool| t.as_bytes().iter().all(f);
    let at = name.get(..25)?;
    (is(&at[..16], u8::is_ascii_digit) && at.as_bytes()[16] == b'-' && is(&at[17..], u8::is_ascii_hexdigit)).then_some(at)
}

pub(super) fn age(file: &Path) -> Option<Duration> {
    fs::metadata(file).ok()?.modified().ok()?.elapsed().ok()
}

/// Whether this is a file of `mail` that a Store wrote: the cache folder can be one that others use too.
fn is_ours(file: &Path) -> bool {
    file.file_name().is_some_and(|n| ["%-#.json", "#.tmp"].iter().any(|p| matches(p, &n.to_string_lossy())))
}

fn ends(file: &Path, end: &str) -> bool {
    file.file_name().is_some_and(|n| n.to_string_lossy().ends_with(end))
}

/// What is in a folder, by name: the oldest first.
pub(super) fn files(dir: &Path, end: &str) -> Vec<PathBuf> {
    let mut all: Vec<PathBuf> = fs::read_dir(dir).into_iter().flatten().flatten().map(|e| e.path()).filter(|p| ends(p, end)).collect();
    all.sort();
    all
}

fn json(file: &Path) -> Option<Json> {
    Json::parse(&fs::read_to_string(file).ok()?).ok()
}

/// Under another name first, so that nobody reads half of it; only this user can read it from its first byte.
fn write(file: &Path, data: &Json) {
    let Some(new) = crate::crypto::random_hex(6).ok().map(|r| file.with_file_name(format!("{r}.tmp"))) else { return };
    let done = lock::new_file(&new).and_then(|mut f| f.write_all(data.to_json_string().as_bytes())).and_then(|_| fs::rename(&new, file));
    if done.is_err() {
        let _ = fs::remove_file(new);
    }
}

#[cfg(all(test, unix))]
mod tests {
    use super::*;
    use crate::temp::Temp;
    use std::os::unix::fs::PermissionsExt;

    fn store() -> (Temp, ActivityStore) {
        let dir = Temp::new("lyn activity é");
        let store = ActivityStore::new(dir.clone());
        (dir, store)
    }

    fn mail(subject: &str) -> Message {
        Message::new("Shop <shop@lyn.test>", "ann@lyn.test", subject).text("Hello")
    }

    fn mode(p: &Path) -> u32 {
        fs::metadata(p).unwrap().permissions().mode() & 0o777
    }

    #[test]
    fn keeps_only_where_and_as_long_as_studio_is_in_use() {
        let (dir, s) = store();
        let on = dir.join("studio/on.json");
        assert!(!s.may_keep() && !on.exists(), "nobody has looked at Studio");
        s.renew();
        assert!(s.may_keep() && mode(&on) == 0o600 && mode(&dir.join("studio")) == 0o700);
        let first = fs::read_to_string(&on).unwrap();
        let j = Json::parse(&first).unwrap();
        assert!((j["until"].as_i64().unwrap() - now_unix() as i64 - 86_400).abs() < 5 && j["machine"].as_str() == Some(&lock::machine()));
        s.add_mail(&mail("a"), "smtp", "sent", SystemTime::now(), None, &[]);

        // A folder that was copied to another machine: nothing is kept there, and nothing deleted
        let write_on = |machine: &str, until: i64| fs::write(&on, Json::from_pairs([("machine", Json::from(machine)), ("until", Json::Int(until))]).to_json_string()).unwrap();
        write_on("somewhere else", now_unix() as i64 + 500);
        assert!(!s.may_keep() && s.mails().len() == 1);
        s.renew();
        assert!(s.may_keep(), "the next look at Studio puts it right");
        // The time is over: what is there goes
        write_on(&lock::machine(), now_unix() as i64);
        assert!(!s.may_keep() && s.mails().is_empty());
        for broken in ["", "[]", "{\"machine\":1,\"until\":\"x\"}", "{"] {
            fs::write(&on, broken).unwrap();
            assert!(!s.may_keep(), "{broken}");
        }
        s.renew();
        assert!(s.may_keep());

        // This process: only when it was told to
        assert!(keeping().is_none() && !is_keeping());
    }

    #[test]
    fn keeps_mails_within_its_limits() {
        let (dir, s) = store();
        let at = |seconds: u64| SystemTime::now() - Duration::from_secs(seconds);
        let mut m = mail(&"é".repeat(1200)).html("<p>é</p>".repeat(50_000)).attach("a.pdf", "application/pdf", b"SECRET BYTES".to_vec());
        (m.cc, m.bcc, m.reply_to) = (vec!["Bo <bo@lyn.test>".into(); 120], vec!["cy@lyn.test".into()], Some("re@lyn.test".into()));
        s.add_mail(&m, "smtp", "failed", at(1), Some("no answer from redis://app:S3cr/et@1@mail.test"), &[("Date".into(), "today".into())]);
        let (id, got) = s.mails().remove(0);
        assert!(stamp_of(&id) == Some(&id) && mode(&dir.join(format!("studio/mail/{id}.json"))) == 0o600 && mode(&dir.join("studio/mail")) == 0o700);
        assert_eq!((got["recipients"].as_i64(), got["cc"].as_array().map(<[Json]>::len), got["subject"].as_str().map(|t| t.chars().count())), (Some(122), Some(100), Some(1001)));
        assert_eq!((got["error"].as_str(), got["cut"].as_bool(), got["text"].as_str()), (Some("no answer from redis://••••••••@mail.test"), Some(true), Some("Hello")));
        assert!(got["html"].as_str().is_some_and(|h| h.ends_with('…') && h.len() <= BODY_BYTES + 3));
        assert_eq!(got["attachments"].to_json_string(), r#"[{"name":"a.pdf","type":"application/pdf","bytes":12}]"#);
        assert!(!got.to_json_string().contains("SECRET BYTES") && !got.to_json_string().contains("S3cr"));
        assert_eq!(got["headers"].to_json_string(), r#"[{"name":"Date","value":"today"}]"#);

        // 60 mails: the newest 50, newest first
        for i in 0..60 {
            s.add_mail(&mail(&i.to_string()), "log", "logged", at(0), None, &[]);
        }
        let all = s.mails();
        assert_eq!((all.len(), all[0].1["subject"].as_str(), all[49].1["subject"].as_str()), (50, Some("59"), Some("10")));
        assert!(all[0].1["error"].is_null() && all[0].1["html"].is_null() && all[0].1["cut"].as_bool() == Some(false));
        s.clear_mails();
        assert!(s.mails().is_empty());

        // Those older than a day, those over 8 MiB, what isn't a mail, and what a writer left that died
        s.add_mail(&mail("yesterday"), "log", "logged", at(86_401), None, &[]);
        assert!(s.mails().is_empty() && files(&dir.join("studio/mail"), "").is_empty());
        for i in 0..40 {
            s.add_mail(&mail(&i.to_string()).text("x".repeat(300_000)), "log", "logged", at(0), None, &[]);
        }
        let n = s.mails().len();
        assert!((30..33).contains(&n), "{n}");
        s.clear_mails();
        let folder = dir.join("studio/mail");
        fs::write(folder.join(format!("{}.json", stamp(at(0)).unwrap())), "{\"subject\":1}").unwrap();
        fs::write(folder.join("0123456789ab.tmp"), "half").unwrap();
        fs::write(folder.join("ba9876543210.tmp"), "half").unwrap();
        File::options().write(true).open(folder.join("0123456789ab.tmp")).unwrap().set_modified(at(61)).unwrap();
        assert!(s.mails().is_empty() && !folder.join("0123456789ab.tmp").exists() && folder.join("ba9876543210.tmp").exists());
    }

    #[test]
    fn a_store_that_cant_be_written_says_nothing() {
        let (dir, s) = store();
        fs::write(dir.join("studio"), "a file").unwrap();
        s.renew();
        s.add_mail(&mail("a"), "log", "logged", SystemTime::now(), None, &[]);
        assert!(!s.may_keep() && s.mails().is_empty() && s.run_started("k").is_none() && s.runs().is_empty() && s.runs_folder().is_none());
        s.clear_mails();
    }

    #[test]
    fn knows_how_the_last_run_of_each_task_ended() {
        let (dir, s) = store();
        let keys = task_keys(["clean", "report", "clean"].into_iter());
        assert!(keys.iter().all(|k| k.len() == 40) && keys[0] != keys[2] && keys == task_keys(["clean", "report", "clean"].into_iter()));
        assert_eq!(keys[1], task_keys(["report"].into_iter())[0], "wherever it is");

        let run = s.run_started(&keys[0]).unwrap();
        assert!(mode(&run.file) == 0o600 && fs::read_to_string(&run.file).unwrap() == "1");
        assert_eq!(s.runs()[&keys[0]], Runs { running: true, last: None });
        s.run_ended(run, Some(12.3456), None, &keys);
        let ran = s.runs()[&keys[0]].clone();
        let last = ran.last.unwrap();
        assert_eq!((ran.running, last.status.as_str(), last.duration_ms, last.error), (false, "ran", Some(12.35), None));
        assert!((last.at[..16].parse::<i64>().unwrap() / 1_000_000 - now_unix() as i64).abs() < 5);
        assert!(files(&dir.join("studio/runs"), "").is_empty());

        // One that failed without a word, while another one runs
        let (failed, other) = (s.run_started(&keys[1]).unwrap(), s.run_started(&keys[1]).unwrap());
        s.run_ended(failed, None, Some(" "), &keys);
        let of = s.runs()[&keys[1]].clone();
        assert!(of.running && of.last.as_ref().is_some_and(|l| l.error.as_deref() == Some("The task failed") && l.duration_ms.is_none()));

        // A process that is gone: its file is there and nobody has it
        let Run { file, lock, .. } = other;
        lock::give_back(lock);
        assert!(file.exists());
        let of = s.runs()[&keys[1]].clone();
        assert!(!of.running && of.last.as_ref().is_some_and(|l| l.error.as_deref() == Some(DIED) && l.status == "failed"));
        // (one that is empty isn't locked yet)
        let new = file.with_file_name(format!("{}-{}.run", stamp(SystemTime::now()).unwrap(), keys[2]));
        fs::write(&new, "").unwrap();
        assert!(!s.runs().contains_key(&keys[2]));

        // The next end puts that into the list, and forgets the tasks that are gone
        let run = s.run_started(&keys[0]).unwrap();
        s.run_ended(run, Some(1.0), Some("x"), &keys[..2]);
        assert!(!file.exists() && new.exists());
        assert_eq!(s.runs().len(), 2);
        let run = s.run_started(&keys[0]).unwrap();
        s.run_ended(run, Some(1.0), None, &keys[..1]);
        assert_eq!(s.runs().keys().collect::<Vec<_>>(), [&keys[0]]);

        // A list that can't be read is replaced; one that somebody holds isn't waited for
        fs::write(dir.join("studio/schedule.json"), "nonsense").unwrap();
        assert!(s.runs().is_empty());
        let run = s.run_started(&keys[0]).unwrap();
        s.run_ended(run, Some(1.0), None, &keys);
        assert_eq!(s.runs().len(), 1);
        let held = lock::lock_file(&dir.join("studio/schedule.lock")).unwrap();
        assert!(lock::alone(&held));
        let (run, at) = (s.run_started(&keys[1]).unwrap(), std::time::Instant::now());
        s.run_ended(run, Some(1.0), None, &keys);
        assert!(at.elapsed() < Duration::from_secs(2) && !s.runs().contains_key(&keys[1]));
        // Somebody has it for a moment: the end is noted all the same
        let run = s.run_started(&keys[1]).unwrap();
        std::thread::scope(|scope| {
            scope.spawn(|| {
                std::thread::sleep(Duration::from_millis(200));
                lock::give_back(held);
            });
            s.run_ended(run, Some(1.0), None, &keys);
        });
        assert!(s.runs().contains_key(&keys[1]));
    }
}
