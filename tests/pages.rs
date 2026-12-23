//! Studio's and the Admin Console's pages, used as a person does: lyn-php's cases (`tests/js`) run them with what this
//! port's own server answers, about an app that has something in every section (`tests/pages_app`) and about one with
//! nothing. All of them run in the small DOM of `dom.js`, those of `activity.js` once more in jsdom.
#![cfg(all(feature = "sqlite", unix))]

mod common;
mod contract;

use std::path::Path;
use std::sync::Arc;

use common::Server;
use lyn::admin::{AdminOptions, AdminPanel};
use lyn::db::Connection;
use lyn::dev::{Profiler, Studio};
use lyn::http::{OutboundClient, OutboundResponse};
use lyn::live::LiveHub;
use lyn::schedule::Scheduler;
use lyn::{App, Json, Request};

const REPO: &str = "lynjsx/rust-components";
const COMMIT: &str = "a1b2c3d4a1b2c3d4a1b2c3d4a1b2c3d4a1b2c3d4";
const BADGE: &str = "components/Feedback/StatusBadge";
const UI: &str = concat!(env!("CARGO_MANIFEST_DIR"), "/src/dev/ui");

/// Where this port says something else than lyn-php, whose words the cases have.
const CHANGES: &[(&str, &str, &str)] = &[
    // One database, and an app doesn't say which: the sections of the page are tested all the same
    ("pages.js", "const file = name =>", "answers.studio.overview.features.push('db.connections');\nanswers.studio['db/connections'] = { default: 'default', connections: [{ name: 'default', driver: 'sqlite' }] };\nconst file = name =>"),
    ("pages.js", "'graph/null': 'Lost.lyn'", "'graph/null': 'lost.lynrs'"),
    ("pages.js", "'ui/export': 'Card.lyn'", "'ui/export': 'card.lynrs'"),
    ("pages.js", "'diagnostics/null': 'never closed', 'diagnostics/files': 'Card.lyn'", "'diagnostics/null': 'broken.lynrs', 'diagnostics/files': 'card.lynrs'"),
    ("pages.js", "'activity/live': 'orders:{id}'", "'activity/live': 'orders:*'"),
    ("pages.js", "lynjsx/php-components", REPO),
    ("pages.js", "function Demo", "fn Demo"),
    ("access.js", "lynjsx/php-components", REPO),
    // No transport of its own keeps mails in memory: here they are in a log
    ("activity.js", "m.transport === 'memory'", "m.transport === 'log'"),
    ("activity.js", "Transport: 'memory'", "Transport: 'log'"),
    ("activity.js", "'memory', 'logged', 'failed', '(no subject)', '+ 2 more recipients', 'custom'", "'log', 'logged', 'failed', '(no subject)', '+ 2 more recipients', 'smtp'"),
    ("activity.js", ".includes('X-Order')", ".includes('Message-ID')"),
    // Patterns are written with a star, and events have no names
    ("activity.js", "'orders:{id}', 'pattern', 'job:17', 'finished'", "'orders:*', 'pattern', 'job:17'"),
    ("activity.js", "['ID', 'Channel', 'Event', 'Payload', 'Time']", "['ID', 'Channel', 'Payload', 'Time']"),
    // Jobs say on a channel of their own how far they are
    ("activity.js", "['orders', 'job:17'], 'what can be sent to", "['orders', 'job:17', 'job.2', 'job.1'], 'what can be sent to"),
    // Tasks run by UTC and have no descriptions, and one that can't be read is refused when the app starts
    ("activity.js", "'clean-up', 'Old <files> go', '0 3 * * *', 'Asia/Tokyo', 'never', 'No space left', 'Invalid cron expression'", "'clean-up', '0 3 * * *', 'UTC', 'never', 'No space left'"),
    ("activity.js", "0 3 * * *Asia/Tokyo", "0 3 * * *UTC"),
];

/// What a page asks its server for, and gets: `{studio: {"<action>": answer}, admin: {...}}`.
struct Answers(Vec<(String, Json)>, Vec<(String, Json)>);

impl Answers {
    #[track_caller]
    fn keep(&mut self, side: &str, action: &str, status: u16, body: &str) -> Json {
        assert_eq!(status, 200, "{side} {action}: {body}");
        let j = Json::parse(body).unwrap();
        let of = if side == "studio" { &mut self.0 } else { &mut self.1 };
        if side == "studio" {
            contract::check(action.split('?').next().unwrap(), &j);
        }
        of.push((action.into(), j.clone()));
        j
    }

    fn save(self, file: &Path) {
        std::fs::write(file, Json::from_pairs([("studio", Json::from_pairs(self.0)), ("admin", Json::from_pairs(self.1))]).to_json_string()).unwrap();
    }
}

/// A library on GitHub with one component.
fn github(r: &lyn::http::OutboundRequest) -> Result<OutboundResponse, String> {
    let body = match r.url.rsplit('/').next().unwrap() {
        "main" => format!(r#"{{"sha":"{COMMIT}"}}"#),
        "registry.json" => format!(
            r#"{{"components":[{{"name":"StatusBadge","version":"1.1.0","category":"Feedback","author":"Jane Dev","website":"https://janedev.example","contributedAt":"2026-12-10","description":"A small pill","tags":["badge","status"],
            "file":"{BADGE}/component/StatusBadge.lynrs","demo":"{BADGE}/demo/Demo.lynrs","docs":"{BADGE}/docs/README.md","faq":"{BADGE}/faq/FAQ.md","image":"{BADGE}/preview.png"}}]}}"#
        ),
        "StatusBadge.lynrs" => "pub fn StatusBadge(label: &str) -> Node {\n    return (<span>{label}</span>);\n}\n".into(),
        "Demo.lynrs" => "pub fn Demo() -> Node {\n    return (<StatusBadge label=\"Online\" />);\n}\n".into(),
        "README.md" => "# StatusBadge\n\nA **pill**.\n".into(),
        "FAQ.md" => "## Why?\n\nBecause.\n".into(),
        _ => return Ok(OutboundResponse { status: 404, headers: vec![], body: b"Not Found".to_vec() }),
    };
    Ok(OutboundResponse { status: 200, headers: vec![], body: body.into() })
}

/// Studio for a folder, without a server.
fn studio_of(dir: &Path) -> Studio {
    let mut s = Studio::new(Arc::new(App::new()), Profiler::new(), dir, Default::default());
    s.remote = s.remote.clone().with_client(OutboundClient::with_mock(github));
    s.live = Some(LiveHub::new());
    s.use_schedule(&Scheduler::new());
    s
}

fn request(path: &str) -> Request {
    let mut r = Request::new("GET", path);
    for (name, value) in [("Host", "localhost"), ("X-Lyn-Studio", "1"), ("X-Lyn-Admin", "1"), ("Sec-Fetch-Site", "same-origin")] {
        r.set_header(name, value);
    }
    r
}

/// The library as Studio lists it, and each of its files.
fn library(answers: &mut Answers, s: &Studio) {
    let mut ask = |action: String| {
        let r = s.handle_http(&request(&format!("/_lyn/studio/api/{action}")));
        answers.keep("studio", &action, r.status, &r.body_string());
    };
    ask(format!("ui/remote?repo={REPO}&branch=main"));
    for file in ["component/StatusBadge.lynrs", "demo/Demo.lynrs", "docs/README.md", "faq/FAQ.md"] {
        ask(format!("ui/remote/preview?file={BADGE}/{file}&repo={REPO}&branch={COMMIT}"));
    }
}

/// Every answer the pages read about the app that has everything.
fn everything() -> Answers {
    let (dir, exe) = common::app_in("tests/pages_app", "pages/everything", "APP_NAME=Shop\nAPP_ENV=development\nAPP_KEY=abcdefabcdefabcdefabcdefabcdefab\n");
    let mut all = Answers(vec![], vec![]);
    let ask = |s: &Server, method: &str, path: &str, cookie: &str, body: &str| {
        let cookie = format!("Cookie: {cookie}");
        s.ask(method, path, &["X-Lyn-Studio: 1", "X-Lyn-Admin: 1", "Content-Type: application/json", "Sec-Fetch-Site: same-origin", &cookie], body)
    };
    let done = |s: &Server, method: &str, path: &str, cookie: &str, body: &str| {
        let (status, head, answer) = ask(s, method, path, cookie, body);
        assert!(matches!(status, 200 | 204), "{method} {path}: {status} {answer}");
        (head, answer)
    };
    let sign_in = |s: &Server| {
        let (head, answer) = done(s, "POST", "/_lyn/admin/api/dev-login", "", r#"{"id":"1"}"#);
        let cookies: Vec<&str> = head.lines().filter_map(|l| l.strip_prefix("Set-Cookie: ")).map(|c| c.split(';').next().unwrap()).collect();
        (cookies.join("; "), answer)
    };
    let s = Server::start_in(&dir, exe, &[]);
    done(&s, "POST", "/api/start", "", "{}");
    done(&s, "POST", "/_lyn/studio/api/queue/work", "", "{}");
    let (cookie, _) = sign_in(&s);
    let rbac = |what: &str, body: &str| Json::parse(&done(&s, "POST", &format!("/_lyn/admin/api/rbac/{what}"), &cookie, body).1).unwrap();
    rbac("permissions", r#"{"key":"cards.print","label":"Print cards","group":"Cards","description":"On paper"}"#);
    let role = rbac("roles", r#"{"name":"Editors","description":"Who edit","permissions":["cards.view","cards.print"]}"#)["role"]["id"].to_json_string();
    rbac("groups", &format!(r#"{{"name":"Desk","description":"The desk","roleIds":[{role}],"memberIds":["2"]}}"#));
    drop(s);
    // (the profiler has only what comes now)
    let s = Server::start_in(&dir, exe, &[]);
    done(&s, "POST", "/api/tell", "", "{}");
    for (id, status) in [("0:clean-up", "ran"), ("1:report", "failed")] {
        assert!(done(&s, "POST", "/_lyn/studio/api/schedules/run", "", &format!(r#"{{"id":"{id}"}}"#)).1.contains(status), "{id}");
    }
    assert_eq!((s.get("/?q=1").0, s.call("save_card", r#"["x",1]"#).as_str(), s.get("/api/cards").0), (200, Some("x"), 401));

    let mut read = |s: &Server, action: &str| {
        let (status, _, body) = ask(s, "GET", &format!("/_lyn/studio/api/{action}"), "", "");
        all.keep("studio", action, status, &body)
    };
    for action in ["overview", "routes", "services", "middlewares", "impersonation", "db/tables", "db/rows?table=users&page=1", "migrations", "queue", "live", "schedules", "cache", "ui/catalog"] {
        read(&s, action);
    }
    for m in read(&s, "mail")["messages"].as_array().unwrap() {
        read(&s, &format!("mail/message?id={}", m["id"].as_str().unwrap()));
    }
    read(&s, "profiler");
    // With a file that doesn't compile, and one that uses a component there isn't; the server goes on with the app it has
    std::fs::write(dir.join("ui/components/broken.lynrs"), "pub fn Broken() -> Node {\n    return (<div>);\n}\n").unwrap();
    std::fs::write(dir.join("ui/components/lost.lynrs"), "pub fn Lost() -> Node {\n    return (<Missing title=\"x\" />);\n}\n").unwrap();
    read(&s, "graph");
    read(&s, "diagnostics");
    library(&mut all, &studio_of(&dir));

    let (cookie, signed) = sign_in(&s);
    all.keep("admin", "dev-login", 200, &signed);
    for action in ["schema", "docs", "rbac", "rbac/inspect?userId=2&check=cards.view"] {
        let (status, _, body) = ask(&s, "GET", &format!("/_lyn/admin/api/{action}"), &cookie, "");
        all.keep("admin", action, status, &body);
    }
    all
}

/// The same about a folder with nothing in it, and a database that is there and empty: it stays so.
fn nothing() -> Answers {
    let dir = Path::new(env!("CARGO_TARGET_TMPDIR")).join("pages/nothing");
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(dir.join("ui/pages")).unwrap();
    std::fs::write(dir.join("lyn.json"), "{}").unwrap();
    let db = Connection::open_sqlite(dir.join("empty.sqlite").to_str().unwrap(), false).unwrap();
    let (mut s, a) = (studio_of(&dir), AdminPanel::new(AdminOptions::default()));
    s.db = Some(db);
    let mut all = Answers(vec![], vec![]);
    for action in ["overview", "routes", "services", "middlewares", "impersonation", "graph", "db/tables", "migrations", "queue", "live", "schedules", "mail", "cache", "ui/catalog", "diagnostics", "profiler"] {
        let r = s.handle_http(&request(&format!("/_lyn/studio/api/{action}")));
        all.keep("studio", action, r.status, &r.body_string());
    }
    library(&mut all, &s);
    for action in ["schema", "docs", "rbac"] {
        let r = a.handle_http(&request(&format!("/_lyn/admin/api/{action}")));
        all.keep("admin", action, r.status, &r.body_string());
    }
    assert_eq!(std::fs::metadata(dir.join("empty.sqlite")).unwrap().len(), 0, "reading makes no table");
    all
}

/// The names of the cases in a file.
fn names(dir: &Path, file: &str) -> Vec<String> {
    let code = std::fs::read_to_string(dir.join(file)).unwrap();
    let all: Vec<String> = code.lines().filter(|l| l.starts_with("  ") && !l.starts_with("     ")).filter_map(|l| l.trim_start().strip_prefix("async ")?.strip_suffix("() {")).map(str::to_string).collect();
    assert!(all.len() > 10, "{file} has its cases");
    all
}

#[test]
fn the_pages_of_studio_and_the_console_in_use() {
    let Some(dir) = common::cases_of_pages("pages/js", CHANGES) else { return };
    everything().save(&dir.join("everything.json"));
    nothing().save(&dir.join("nothing.json"));

    // Every view opens, without an error, an `undefined` or a `null` in it
    for (answers, least) in [("everything.json", 80), ("nothing.json", 30)] {
        let (ok, said) = common::node(&dir, &["smoke.js", answers, UI], &[]);
        let views: usize = said.trim_end().strip_suffix(" views, nothing wrong").and_then(|n| n.parse().ok()).unwrap_or(0);
        assert!(ok && views >= least, "{answers}: {said}");
    }

    let activity = names(&dir, "activity.js");
    let mut every = activity.clone();
    every.extend(names(&dir, "pages.js"));
    every.extend(names(&dir, "access.js"));
    let mut runs = vec![("./dom.js", every, vec!["pages.js", UI, "everything.json"])];
    if common::has_jsdom() {
        runs.push(("./jsdom.js", activity, vec!["pages.js", UI, "everything.json", "activity"]));
    }
    for (dom, mut wanted, args) in runs {
        let (_, said) = common::node(&dir, &args, &[("LYN_TEST_DOM", dom)]);
        let (mut seen, mut wrong) = (Vec::new(), Vec::new());
        for line in said.lines() {
            let case = Json::parse(line).unwrap_or_else(|_| panic!("{dom}: {said}"));
            let name = case["name"].as_str().unwrap().to_string();
            if case["ok"].as_bool() != Some(true) {
                wrong.push(format!("{name}: {}", case["message"].as_str().unwrap_or("").chars().take(1500).collect::<String>()));
            }
            seen.push(name);
        }
        assert!(wrong.is_empty(), "{dom}: {} of {} cases\n{}", wrong.len(), seen.len(), wrong.join("\n\n"));
        wanted.sort();
        seen.sort();
        assert_eq!(seen, wanted, "{dom}: every case ran");
    }
}
