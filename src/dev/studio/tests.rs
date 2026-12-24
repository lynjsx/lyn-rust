//! What Studio answers when something is missing, odd, broken or asked for twice. `tests/parity.rs` has the usual answers,
//! from an app that runs.

use std::fs;
#[cfg(feature = "sqlite")]
use std::sync::atomic::{AtomicUsize, Ordering};

use super::*;
use crate::admin::ConsoleUser;
use crate::auth::AuthManager;
#[cfg(feature = "sqlite")]
use crate::db::SqlValue;
use crate::http::outbound::{OutboundClient, OutboundResponse};
use crate::http::Cors;
use crate::queue::DispatchOptions;
use crate::temp::Temp;

/// A folder for an app, with letters in its name that a path can have.
fn folder(name: &str) -> Temp {
    let dir = Temp::new(&format!("lyn studio é🫖 {name}"));
    fs::create_dir_all(dir.join("ui/pages")).unwrap();
    dir
}

fn studio(dir: &Path, env: Env) -> Studio {
    let mut app = App::new();
    app.studio_key = Some(Arc::new(b"a key for the tests of studio, long".to_vec()));
    Studio::new(Arc::new(app), Profiler::new(), dir, env)
}

fn env(text: &str) -> Env {
    let mut e = Env::default();
    e.parse_str(text);
    e
}

fn request(method: &str, action: &str, headers: &[(&str, &str)], body: &[u8]) -> Request {
    let mut r = Request::new(method, format!("/_lyn/studio/api/{}", action));
    r.set_header("Host", "localhost:8080");
    r.set_header("X-Lyn-Studio", "1");
    for (k, v) in headers {
        r.set_header(k, *v);
    }
    r.body = body.to_vec();
    r
}

fn get(s: &Studio, action: &str) -> (u16, Json) {
    let r = s.handle_http(&request("GET", action, &[], b""));
    (r.status, Json::parse(&r.body_string()).unwrap())
}

fn post(s: &Studio, action: &str, body: &str) -> (u16, Json) {
    let r = s.handle_http(&request("POST", action, &[], body.as_bytes()));
    (r.status, Json::parse(&r.body_string()).unwrap())
}

fn said(answer: &(u16, Json)) -> &str {
    answer.1["error"].as_str().unwrap_or_else(|| panic!("no error: {} {}", answer.0, answer.1.to_json_string()))
}

#[cfg(feature = "sqlite")]
fn database(dir: &Path, sql: &str) -> Connection {
    let db = Connection::open_sqlite(&dir.join("test.sqlite").to_string_lossy(), true).unwrap();
    db.exec(sql).unwrap();
    db
}

// --- Nothing there -----------------------------------------------------------------------------------------------------

#[test]
fn an_app_with_nothing() {
    let dir = folder("nothing");
    let s = studio(&dir, Env::default());
    let (_, o) = get(&s, "overview");
    for k in ["filesCount", "componentsCount", "pagesCount", "tablesCount", "recentRequests", "recentErrors"] {
        assert_eq!(o[k].as_i64(), Some(0), "{k}");
    }
    assert_eq!((o["dbConnected"].as_bool(), &o["dbDriver"], o["env"].to_json_string().as_str()), (Some(false), &Json::Null, "[]"));
    assert_eq!(o["lastCompile"]["totalFiles"].as_i64(), Some(0));
    for (action, answer) in [
        ("routes", r#"{"pages":[],"endpoints":[],"serverFunctions":[]}"#),
        ("services", r#"{"self":"app","services":[]}"#),
        ("impersonation", r#"{"currentUser":null,"isImpersonating":false,"impersonatorId":null,"accounts":[]}"#),
        ("db/tables", r#"{"connected":false,"tables":[]}"#),
        ("migrations", r#"{"connected":false,"migrations":[]}"#),
        ("queue", r#"{"connected":false,"initialized":false,"stats":null,"jobs":[],"failed":[],"progress":[]}"#),
        ("profiler", r#"{"entries":[]}"#),
        ("diagnostics", r#"{"files":0,"checked":[],"problems":[]}"#),
    ] {
        let (status, j) = get(&s, action);
        assert_eq!((status, j.to_json_string().as_str()), (200, answer), "{action}");
    }
    let (_, g) = get(&s, "graph");
    assert_eq!((g["components"].as_array().map(<[_]>::len), g["contexts"].as_array().map(<[_]>::len)), (Some(0), Some(0)));
    let (_, c) = get(&s, "ui/catalog");
    assert!(c["catalog"].as_array().unwrap().iter().all(|i| i["installed"].as_bool() == Some(false)), "{}", c.to_json_string());
    assert_eq!((c["tables"].to_json_string().as_str(), c["files"].to_json_string().as_str(), c["componentsDir"].as_str()), ("[]", "[]", Some("ui/components")));

    assert_eq!(get(&s, "live").0, 404);
    assert_eq!(get(&s, "db/rows?table=users"), (400, Json::from_pairs([("error", Json::from("Database is not connected"))])));
    for action in ["db/query", "migrations/run", "migrations/rollback", "queue/work", "queue/retry", "queue/forget"] {
        let a = post(&s, action, r#"{"sql":"SELECT 1","id":1}"#);
        assert_eq!((a.0, said(&a)), (400, "Database is not connected"), "{action}");
    }
    assert_eq!(post(&s, "env/reveal", r#"{"key":"HOME"}"#).0, 404, "the process's own aren't shown");
}

/// The database that lyn.json names is there without the setup opening it, and never made by looking.
#[cfg(feature = "sqlite")]
#[test]
fn the_database_of_lyn_json() {
    let dir = folder("found");
    let s = studio(&dir, Env::default());
    assert_eq!(get(&s, "db/tables").1["connected"].as_bool(), Some(false));
    assert!(!dir.join("database").exists(), "looking makes no file");
    fs::create_dir_all(dir.join("database")).unwrap();
    Connection::open_sqlite(&dir.join("database/app.sqlite").to_string_lossy(), true).unwrap().exec("CREATE TABLE teas (id INTEGER)").unwrap();
    assert_eq!(get(&s, "db/tables").1["tables"][0]["name"].as_str(), Some("teas"));
    // It has a database now, and still no queue
    let q = get(&s, "queue").1;
    assert_eq!((q["connected"].as_bool(), q["initialized"].as_bool(), q["stats"]["pending"].as_i64()), (Some(true), Some(false), Some(0)));
    let a = post(&s, "queue/work", "{}");
    assert_eq!((a.0, said(&a)), (400, "Database is not connected"), "that of the jobs");
    // No folder for migrations is no migration
    let m = get(&s, "migrations").1;
    assert_eq!((m["connected"].as_bool(), m["migrations"].to_json_string().as_str()), (Some(true), "[]"));
    assert_eq!(post(&s, "migrations/run", "").1["applied"].to_json_string(), "[]");
    assert_eq!(post(&s, "migrations/rollback", "").1["rolledBack"].to_json_string(), "[]");
}

// --- What is sent ------------------------------------------------------------------------------------------------------

#[test]
fn bodies_of_any_kind() {
    let dir = folder("bodies");
    let mut s = studio(&dir, env("NAME=x\n"));
    s.queue = Some(Queue::memory());
    s.cache = Some(Cache::memory(9));
    #[cfg(feature = "sqlite")]
    {
        s.db = Some(database(&dir, "CREATE TABLE t (id INTEGER)"));
    }
    for action in CHANGES {
        for junk in ["{", "nope", "{\"a\":1,}", "\u{0}", "{\"a\":\"\\ud800\"", "[1,2", "[]", "null", "7", "\"text\""] {
            let a = post(&s, action, junk);
            assert_eq!((a.0, said(&a)), (400, "Send a JSON object"), "{action} {junk:?}");
        }
        assert_eq!(s.handle_http(&request("POST", action, &[], &[b'"', 0xff, b'"'])).status, 400, "{action}: not UTF-8");
    }
    // Without what it needs, and with something else in its place
    for (action, without, fields) in [
        ("impersonation/start", 400, &["id", "email"][..]), ("env/reveal", 404, &["key"]), ("db/query", 400, &["sql", "allowWrite"]), ("queue/work", 200, &["queue", "maxJobs"]),
        ("queue/retry", 400, &["id", "all"]), ("queue/forget", 400, &["id", "all"]), ("cache/forget", 422, &["key"]), ("ui/remote/install", 400, &["file", "commit", "force"]),
        ("ui/add", 400, &["name", "force"]), ("ui/crud", 400, &["model"]), ("ui/export", 400, &["file", "name", "version", "author", "description"]), ("ui/install", 400, &["bundle", "force"]),
    ] {
        for body in ["", "{}", " \n"] {
            assert_eq!(post(&s, action, body).0, without, "{action} {body:?}");
        }
        // (without a database that is what is said first)
        for field in fields.iter().filter(|_| action != "db/query" || cfg!(feature = "sqlite")) {
            for v in ["[]", "{}", "[1]", "{\"a\":1}"] {
                let a = post(&s, action, &format!(r#"{{"{field}":{v}}}"#));
                assert!(a.0 == 422 && said(&a).starts_with(&format!("\"{field}\" must be ")), "{action} {field} {v}: {} {}", a.0, a.1.to_json_string());
            }
        }
    }
    for flag in ["force", "auth", "virtual"] {
        assert_eq!(said(&post(&s, "ui/crud", &format!(r#"{{"model":"tea","{flag}":"yes"}}"#))), format!("\"{flag}\" must be true or false"));
    }
    for (field, to) in [("repo", "7"), ("branch", "true"), ("fields", "[\"title\"]")] {
        let action = if field == "fields" { "ui/crud" } else { "ui/remote/install" };
        let a = post(&s, action, &format!(r#"{{"model":"tea","file":"a.lynrs","{field}":{to}}}"#));
        assert!(field == "repo" || a.0 == 422, "{field}: {} {}", a.0, a.1.to_json_string());
    }
    // Only a commit is one: another word would install what the branch is at by now
    for commit in ["main", "abc123", "zzzzzzzzzzzzzzzzzzzzzzzzzzzzzzzzzzzzzzzz"] {
        let a = post(&s, "ui/remote/install", &format!(r#"{{"file":"a.lynrs","commit":"{commit}"}}"#));
        assert!(a.0 == 422 && said(&a).contains("\"commit\""), "{commit}");
    }
    assert_eq!(s.handle_http(&request("HEAD", "queue/work", &[], b"")).status, 405);
}

#[test]
fn only_for_this_computer() {
    let dir = folder("closed");
    let mut s = studio(&dir, Env::default());
    let mut far = request("GET", "overview", &[], b"");
    far.remote_addr = "203.0.113.9:4000".into();
    assert_eq!(s.handle_http(&far).status, 403);
    assert_eq!(s.handle_http(&request("GET", "overview", &[("Host", "evil.example.com")], b"")).status, 403);
    assert_eq!(s.handle_http(&Request::new("GET", "/_lyn/studio/../secret")).status, 404);
    let mut frame = request("GET", "ui/remote/demo?file=a&demo=b", &[("Sec-Fetch-Site", "cross-site")], b"");
    assert_eq!(s.handle_http(&frame).status, 403);
    frame.set_header("Sec-Fetch-Site", "none");
    let r = s.handle_http(&frame);
    assert!(r.status == 403 && r.body_string().contains("only shows this page inside Studio"), "{}", r.body_string());
    s.production = true;
    assert_eq!((get(&s, "overview").0, s.handle_http(&Request::new("GET", "/_lyn/studio")).status), (403, 403));
}

/// What `.env` has comes back as it was, and secrets only when they are asked for.
#[test]
fn odd_variables() {
    let dir = folder("env");
    let odd = "Tä \"q\" 'x' </script> 🫖 \\ $";
    let mut vars = Env::default();
    vars.set("SHOP_NAME", odd);
    vars.set("API_TOKEN", "sk_live_é🫖_0123456789");
    vars.set("SHORT_SECRET", "abc");
    let s = studio(&dir, vars);
    let (_, o) = get(&s, "overview");
    let row = |k: &str| o["env"].as_array().unwrap().iter().find(|e| e["key"].as_str() == Some(k)).unwrap().clone();
    assert_eq!((row("SHOP_NAME")["value"].as_str(), row("SHOP_NAME")["masked"].as_bool()), (Some(odd), Some(false)));
    assert!(!o.to_json_string().contains("0123456789") && !o.to_json_string().contains("abc"), "{}", o["env"].to_json_string());
    assert_eq!(post(&s, "env/reveal", r#"{"key":"API_TOKEN"}"#).1["value"].as_str(), Some("sk_live_é🫖_0123456789"));
    assert_eq!(post(&s, "env/reveal", r#"{"key":"API_TOKEN\u0000"}"#).0, 404);
}

// --- Database ----------------------------------------------------------------------------------------------------------

#[cfg(feature = "sqlite")]
#[test]
fn tables_and_values_of_any_kind() {
    let dir = folder("odd tables");
    let mut s = studio(&dir, Env::default());
    let odd = "Tä \"x\" </script> 🫖\nnew";
    let db = database(&dir, "CREATE TABLE empty (id INTEGER PRIMARY KEY); CREATE TABLE loose (a, b); CREATE TABLE sqlitex (id INTEGER); CREATE TABLE many (n INTEGER)");
    let q = |n: &str| format!("\"{}\"", n.replace('"', "\"\""));
    db.exec(&format!("CREATE TABLE {} ({} TEXT, big INTEGER, file BLOB, none TEXT, half REAL)", q(odd), q("größe's 🫖"))).unwrap();
    let text = "a\0b \"q\" 'x' </script>\r\n\u{2028}🫖";
    db.execute(&format!("INSERT INTO {} VALUES (?, ?, ?, NULL, 0.5)", q(odd)), &[SqlValue::from(text), SqlValue::Int(9_007_199_254_740_993), SqlValue::Blob(vec![0, 159, 146, 150])]).unwrap();
    db.exec("WITH RECURSIVE c(n) AS (SELECT 1 UNION ALL SELECT n + 1 FROM c WHERE n < 450) INSERT INTO many SELECT n FROM c").unwrap();
    db.exec("INSERT INTO loose VALUES (1, 'x'), (1, 'x')").unwrap();
    s.db = Some(db);

    let (status, t) = get(&s, "db/tables");
    let rows: Vec<(String, i64)> = t["tables"].as_array().unwrap().iter().map(|t| (t["name"].as_str().unwrap().into(), t["rows"].as_i64().unwrap())).collect();
    assert_eq!((status, rows), (200, vec![(odd.to_string(), 1), ("empty".into(), 0), ("loose".into(), 2), ("many".into(), 450), ("sqlitex".into(), 0)]));

    let mut r = request("GET", "db/rows", &[], b"");
    r.query.insert("table".into(), odd.into());
    let answer = s.handle_http(&r).body_string();
    let j = Json::parse(&answer).unwrap();
    let row = &j["items"][0];
    assert_eq!((row["größe's 🫖"].as_str(), row["big"].as_str(), &row["none"], row["half"].as_f64()), (Some(text), Some("9007199254740993"), &Json::Null, Some(0.5)), "a number that JavaScript would round is a text");
    assert_eq!(row["file"].as_str(), Some("binary, 4 bytes: 0x009f9296"), "a binary value says that it is one");
    assert_eq!(j["columns"][0]["name"].as_str(), Some("größe's 🫖"));

    let page = |q: &str| get(&s, &format!("db/rows?{q}")).1;
    let e = page("table=empty");
    assert_eq!((e["items"].to_json_string().as_str(), e["total"].as_i64(), e["lastPage"].as_i64(), e["columns"][0]["pk"].as_bool()), ("[]", Some(0), Some(1), Some(true)));
    assert_eq!(page("table=loose")["items"].as_array().unwrap().len(), 2, "rows without a key, twice the same");
    let m = page("table=many&page=5&perPage=100");
    assert_eq!((m["items"].as_array().unwrap().len(), m["items"][0]["n"].as_i64(), m["lastPage"].as_i64()), (50, Some(401), Some(5)));
    assert_eq!((m["hasMore"].as_bool(), page("table=many&page=4&perPage=100")["hasMore"].as_bool(), e["hasMore"].as_bool()), (Some(false), Some(true), Some(false)));
    assert_eq!(page("table=many&page=99999999999999999999&perPage=x")["items"].as_array().unwrap().len(), 1, "what is no number is 1");
    assert_eq!(page("table=many&page=1000000000")["items"].to_json_string(), "[]");
    assert_eq!(page("table=many&page=-4&perPage=0")["page"].as_i64(), Some(1));
    for unknown in ["", "nothing", "many;--", "MANY%00", "sqlite_master"] {
        assert_eq!(get(&s, &format!("db/rows?table={unknown}")).0, 404, "{unknown}");
    }

    // The first 200 are shown, and all of them counted
    let q = post(&s, "db/query", r#"{"sql":"SELECT n FROM many ORDER BY n"}"#).1;
    assert_eq!((q["rows"].as_array().unwrap().len(), q["count"].as_i64()), (200, Some(450)));
    // The largest that is exact in a browser stays a number; bytes that are no UTF-8 are replaced
    let q = post(&s, "db/query", r#"{"sql":"SELECT 9007199254740992 AS a, -9007199254740993 AS b, CAST(x'ff41c3' AS TEXT) AS c, x'ff' AS d, 1e300 AS e"}"#).1;
    assert_eq!(q["rows"][0].to_json_string(), format!(r#"{{"a":9007199254740992,"b":"-9007199254740993","c":"�A�","d":"binary, 1 bytes: 0xff","e":{}}}"#, Json::Float(1e300).to_json_string()));
    let a = post(&s, "db/query", r#"{"sql":"SELECT * FROM nowhere"}"#);
    assert!(a.0 == 500 && said(&a).contains("nowhere"), "{}", said(&a));
    assert_eq!(post(&s, "db/query", r#"{"sql":"SELECT 1\u0000","allowWrite":true}"#).0, 500);
    // A long one shows how it starts, and bytes that are a text are that text
    let q = post(&s, "db/query", r#"{"sql":"SELECT CAST(x'ff' || zeroblob(1234567) AS BLOB) AS a, CAST('é' AS BLOB) AS b, x'' AS c"}"#).1;
    assert_eq!(q["rows"][0].to_json_string(), format!(r#"{{"a":"binary, 1,234,568 bytes: 0xff{}...","b":"é","c":""}}"#, "00".repeat(31)));
    // A write that was let through is one, and what it breaks stays as it was
    assert_eq!(post(&s, "db/query", r#"{"sql":"INSERT INTO empty VALUES (1)","allowWrite":true}"#).1["affected"].as_i64(), Some(1));
    assert_eq!(post(&s, "db/query", r#"{"sql":"INSERT INTO empty VALUES (1)","allowWrite":true}"#).0, 500);
    assert_eq!(page("table=empty")["total"].as_i64(), Some(1));
    // Several run one after another, and a transaction that is left open doesn't stay open for the app
    let several = |sql: &str| post(&s, "db/query", &Json::from_pairs([("sql", Json::from(sql)), ("allowWrite", Json::Bool(true))]).to_json_string());
    assert_eq!((several("INSERT INTO empty VALUES (2); INSERT INTO empty VALUES (3)").1["affected"].as_i64(), page("table=empty")["total"].as_i64()), (Some(2), Some(3)));
    let a = several("BEGIN; DELETE FROM empty");
    assert!(a.0 == 500 && said(&a).contains("COMMIT") && page("table=empty")["total"].as_i64() == Some(3), "{}", said(&a));
    // A query that failed, or that Studio didn't run, leaves the app's connection as it was: it can write
    let db = s.db.clone().unwrap();
    for sql in ["SELECT * FROM nowhere", "SELECT abs(-9223372036854775808)", "DELETE FROM empty", "PRAGMA query_only = ON", "BEGIN"] {
        assert_ne!(post(&s, "db/query", &Json::from_pairs([("sql", Json::from(sql))]).to_json_string()).0, 200, "{sql}");
        db.exec("DELETE FROM empty; INSERT INTO empty VALUES (7)").unwrap_or_else(|e| panic!("after {sql}: {e}"));
    }
}

/// A table that can't be read says so, and the others are shown.
#[cfg(feature = "sqlite")]
#[test]
fn one_broken_table() {
    let dir = folder("broken table");
    let mut s = studio(&dir, Env::default());
    let db = database(&dir, "CREATE TABLE \"order-items\" (id INTEGER PRIMARY KEY); CREATE TABLE \"it's \"\"x\"\"\" (a); INSERT INTO \"order-items\" VALUES (1)");
    db.exec("CREATE TABLE broken (x)").unwrap();
    let (page, size) = (db.scalar_int("SELECT rootpage FROM sqlite_master WHERE name = 'broken'", &[]).unwrap(), db.scalar_int("PRAGMA page_size", &[]).unwrap());
    drop(db);
    // Its page of the file is overwritten, as a bad disk does
    let file = dir.join("test.sqlite");
    let mut bytes = fs::read(&file).unwrap();
    let at = ((page - 1) * size) as usize;
    bytes[at..at + 100].fill(0xff);
    fs::write(&file, bytes).unwrap();
    s.db = Some(database(&dir, ""));
    let (status, t) = get(&s, "db/tables");
    let all: Vec<_> = t["tables"].as_array().unwrap().iter().map(|t| (t["name"].as_str().unwrap(), t["rows"].as_i64(), t["columns"].as_array().unwrap().len(), t.get("error").is_some())).collect();
    assert_eq!((status, all), (200, vec![("broken", None, 0, true), ("it's \"x\"", Some(0), 1, false), ("order-items", Some(1), 1, false)]));
    assert!(t["tables"][0]["error"].as_str().unwrap().contains("malformed"), "{}", t.to_json_string());
    assert_eq!(get(&s, "db/rows?table=order-items").1["total"].as_i64(), Some(1));
    let a = get(&s, "db/rows?table=broken");
    assert!(a.0 == 500 && said(&a).contains("malformed"));
}

#[cfg(feature = "sqlite")]
#[test]
fn migrations_that_fail_and_that_run_twice() {
    let dir = folder("migrations");
    let to = dir.join("database/migrations");
    fs::create_dir_all(&to).unwrap();
    let mut s = studio(&dir, Env::default());
    s.db = Some(database(&dir, ""));
    // (Windows line ends too)
    fs::write(to.join("001_teas.sql"), "CREATE TABLE teas (id INTEGER);\r\nINSERT INTO teas VALUES (1);\r\n\r\n-- down\r\nDROP TABLE teas;\r\n").unwrap();
    fs::write(to.join("002_broken.sql"), "CREATE TABLE half (id INTEGER);\nINSERT INTO nowhere VALUES (1);\n-- down\nDROP TABLE half;\n").unwrap();
    let a = post(&s, "migrations/run", "{}");
    assert!(a.0 == 500 && said(&a).starts_with("002_broken: "), "{}", said(&a));
    let states = |s: &Studio| get(s, "migrations").1["migrations"].as_array().unwrap().iter().map(|m| m["status"].as_str().unwrap().to_string()).collect::<Vec<_>>();
    assert_eq!(states(&s), ["ran", "pending"]);
    let tables = |s: &Studio| get(s, "db/tables").1["tables"].as_array().unwrap().iter().map(|t| t["name"].as_str().unwrap().to_string()).collect::<Vec<_>>();
    assert_eq!(tables(&s), ["_lyn_migrations", "teas"], "nothing of the broken one stays");

    fs::write(to.join("002_broken.sql"), "CREATE TABLE half (id INTEGER);\n").unwrap();
    fs::write(to.join("003_more.sql"), "INSERT INTO teas VALUES (3);\n-- down\nDELETE FROM teas WHERE id = 3;\n").unwrap();
    // Two clicks at once: each file runs once
    let ran: Vec<String> = std::thread::scope(|t| {
        let both: Vec<_> = (0..2).map(|_| t.spawn(|| post(&s, "migrations/run", "{}"))).collect();
        both.into_iter().map(|b| b.join().unwrap()).flat_map(|(status, j)| {
            assert_eq!(status, 200, "{}", j.to_json_string());
            j["applied"].as_array().unwrap().iter().map(|n| n.as_str().unwrap().to_string()).collect::<Vec<_>>()
        }).collect()
    });
    let mut each = ran.clone();
    each.sort();
    assert_eq!(each, ["002_broken", "003_more"], "{ran:?}");
    assert_eq!(get(&s, "db/rows?table=teas").1["total"].as_i64(), Some(2));
    // The one without a way back says so
    let a = post(&s, "migrations/rollback", "{}");
    assert!(a.0 == 500 && said(&a).contains("002_broken") && said(&a).contains("-- down"), "{}", said(&a));
    fs::remove_file(to.join("002_broken.sql")).unwrap();
    let a = post(&s, "migrations/rollback", "{}");
    assert!(a.0 == 500 && said(&a).contains("its file is gone"), "{}", said(&a));
}

/// Two processes run the same files: whoever comes second finds them done.
#[cfg(feature = "sqlite")]
#[test]
fn migrations_of_two_processes() {
    let dir = folder("two");
    let to = dir.join("database/migrations");
    fs::create_dir_all(&to).unwrap();
    for i in 0..12 {
        fs::write(to.join(format!("{i:03}_t.sql")), format!("CREATE TABLE t{i} (id INTEGER);\n-- down\nDROP TABLE t{i};\n")).unwrap();
    }
    let file = dir.join("shared.sqlite").to_string_lossy().into_owned();
    let open = || Connection::open_sqlite(&file, true).unwrap();
    let count = |f: &(dyn Fn(&Migrator, &Connection) -> Result<Vec<String>, String> + Sync)| {
        let total = AtomicUsize::new(0);
        std::thread::scope(|t| {
            for db in [open(), open()] {
                let (total, to) = (&total, &to);
                t.spawn(move || total.fetch_add(f(&Migrator::from_dir(to).unwrap(), &db).unwrap().len(), Ordering::Relaxed));
            }
        });
        total.into_inner()
    };
    assert_eq!(count(&Migrator::migrate), 12);
    let left = || open().scalar_int("SELECT COUNT(*) FROM _lyn_migrations", &[]).unwrap();
    assert_eq!(left(), 12);
    while left() > 0 {
        count(&Migrator::rollback);
    }
    assert_eq!(open().list_tables().unwrap(), ["_lyn_migrations"]);
}

// --- Queue and cache ---------------------------------------------------------------------------------------------------

#[test]
fn jobs_by_any_id_and_twice() {
    let dir = folder("queue");
    let mut s = studio(&dir, Env::default());
    let q = Queue::memory();
    q.register("odd 🫖", |_, _| Err("No </script> \"tea\"\n🫖".into()));
    q.register("falls", |_, _| panic!("over"));
    let once = || DispatchOptions { max_attempts: 1, ..Default::default() };
    let odd = q.dispatch("odd 🫖", Json::parse(r#"{"big":9007199254740993,"text":"</script>\u0000"}"#).unwrap(), once()).unwrap();
    s.queue = Some(q.clone());
    let j = get(&s, "queue").1;
    assert_eq!((j["jobs"][0]["name"].as_str(), j["jobs"][0]["payload"]["big"].as_i64()), (Some("odd 🫖"), None));
    assert_eq!(j["jobs"][0]["payload"]["big"].as_str(), Some("9007199254740993"));
    assert!(["availableAt", "createdAt"].iter().all(|k| j["jobs"][0][*k].as_i64().is_some_and(|t| t > 1_700_000_000)) && j["stats"].get("completed").is_none(), "{}", j.to_json_string());
    assert_eq!(said(&post(&s, "queue/work", r#"{"maxJobs":"many"}"#)), "\"maxJobs\" must be a whole number");
    assert_eq!(post(&s, "queue/work", r#"{"queue":"other, ,","maxJobs":"5"}"#).1["processed"].as_i64(), Some(0));
    assert_eq!(post(&s, "queue/work", r#"{"maxJobs":-3}"#).1["processed"].as_i64(), Some(1), "at least one");
    q.dispatch("falls", Json::Null, once()).unwrap();
    assert_eq!(post(&s, "queue/work", r#"{"queue":"default","maxJobs":100000}"#).1["processed"].as_i64(), Some(1));
    assert_eq!(post(&s, "queue/work", "{}").1["processed"].as_i64(), Some(0), "nothing waits");
    let f = get(&s, "queue").1["failed"].clone();
    assert_eq!((f[0]["exception_class"].as_str(), f[1]["exception_class"].as_str(), f[1]["error_message"].as_str()), (Some("panic"), Some("Error"), Some("No </script> \"tea\"\n🫖")));

    // An id is compared as text: "1x" and "01" aren't 1
    for (id, status) in [
        ("\"99\"", 404), ("99", 404), ("9007199254740993", 404), ("\"99999999999999999999\"", 404), ("\"x\"", 404), ("-1", 404), ("0", 404), ("\"0x1\"", 404), ("\"1x\"", 404), ("\"01\"", 404), ("\"1.0\"", 404),
        ("1.5", 422), ("true", 422), ("{}", 422), ("\"\"", 400), ("null", 400),
    ] {
        for action in ["queue/retry", "queue/forget"] {
            let a = post(&s, action, &format!(r#"{{"id":{id}}}"#));
            assert_eq!(a.0, status, "{action} {id}: {}", a.1.to_json_string());
        }
    }
    assert_eq!(q.failed().len(), 2, "none of them is another's");
    // Two clicks at once: it waits once
    let good = std::thread::scope(|t| {
        let both: Vec<_> = (0..2).map(|_| t.spawn(|| post(&s, "queue/retry", &format!(r#"{{"id":"{odd}"}}"#)).0)).collect();
        both.into_iter().map(|b| b.join().unwrap()).collect::<Vec<_>>()
    });
    assert!(good.contains(&200) && good.iter().all(|g| matches!(g, 200 | 404)), "{good:?}");
    assert_eq!(get(&s, "queue").1["stats"]["pending"].as_i64(), Some(1));
    assert_eq!(post(&s, "queue/retry", r#"{"all":true}"#).1["retried"].as_i64(), Some(1), "the one that is still failed");
    assert_eq!(post(&s, "queue/forget", r#"{"all":true}"#).1["removed"].as_i64(), Some(0));
    // What was sent comes back as it was: a number, or a text
    q.work("default", 9);
    let failed = q.failed();
    for (j, sent) in failed.iter().zip([format!("{}", failed[0].id), format!("\"{}\"", failed[1].id)]) {
        let a = post(&s, "queue/retry", &format!(r#"{{"id":{sent}}}"#)).1;
        assert_eq!((a["jobId"].to_json_string(), a["retried"].as_i64()), (sent, Some(1)), "{}", j.name);
    }
}

struct Broken;
impl crate::cache::CacheStore for Broken {
    fn get(&self, _: &str) -> Result<Option<String>, String> {
        Ok(None)
    }
    fn put(&self, _: &str, _: &str, _: Option<u64>) -> Result<(), String> {
        Ok(())
    }
    fn forget(&self, _: &str) -> Result<(), String> {
        Err("The cache is away".into())
    }
    fn items(&self, _: usize) -> Result<Option<Vec<crate::cache::CacheItem>>, String> {
        Err("The cache is away".into())
    }
}

struct Silent;
impl crate::cache::CacheStore for Silent {
    fn get(&self, _: &str) -> Result<Option<String>, String> {
        Ok(None)
    }
    fn put(&self, _: &str, _: &str, _: Option<u64>) -> Result<(), String> {
        Ok(())
    }
    fn forget(&self, _: &str) -> Result<(), String> {
        Ok(())
    }
}

#[test]
fn caches_of_any_kind() {
    let dir = folder("cache");
    let mut s = studio(&dir, Env::default());
    let c = Cache::memory(500);
    let odd = "k \"é\" </script>\n\0🫖";
    c.put(odd, "a secret value", Some(60)).unwrap();
    s.cache = Some(c.clone());
    let j = get(&s, "cache").1;
    assert_eq!((j["entries"][0]["key"].as_str(), j["entries"][0]["bytes"].as_i64(), j["listed"].as_bool(), &j["error"]), (Some(odd), Some(14), Some(true), &Json::Null));
    assert!(j["entries"][0]["expiresAt"].as_i64().unwrap() > j["now"].as_i64().unwrap() && !j.to_json_string().contains("secret value"));
    assert_eq!(post(&s, "cache/forget", &Json::from_pairs([("key", Json::from(odd))]).to_json_string()).0, 200);
    assert_eq!(c.get(odd).unwrap(), None);
    for i in 0..300 {
        c.put(&format!("k{i}"), "v", None).unwrap();
    }
    let j = get(&s, "cache").1;
    assert_eq!((j["entries"].as_array().unwrap().len(), &j["entries"][0]["expiresAt"]), (200, &Json::Null));
    assert_eq!((post(&s, "cache/flush", "").0, c.items(9).unwrap().unwrap().len()), (200, 0));

    for (cache, name) in [
        (Cache::file(dir.join("kept")).unwrap(), "FileCache"),
        #[cfg(feature = "sqlite")]
        (Cache::database(&database(&dir, "")).unwrap(), "DatabaseCache"),
    ] {
        cache.put(odd, "1234", None).unwrap();
        s.cache = Some(cache);
        let j = get(&s, "cache").1;
        assert_eq!((j["store"].as_str(), j["error"].as_str()), (Some(name), None));
        assert_eq!(post(&s, "cache/flush", "").0, 200);
    }
    // One that the setup didn't give: the last that the app made. (Other tests make some meanwhile)
    s.cache = None;
    let seen = (0..200).any(|n| {
        let own = Cache::memory(9);
        own.put(&format!("mine {n}"), "1", None).unwrap();
        get(&s, "cache").1["entries"][0]["key"].as_str() == Some(&format!("mine {n}"))
    });
    assert!(seen);
    // One that is away, and one that can't say what it has
    s.cache = Some(Cache::new(Broken));
    let j = get(&s, "cache").1;
    assert_eq!((j["listed"].as_bool(), j["entries"].to_json_string().as_str(), j["error"].as_str()), (Some(true), "[]", Some("The cache is away")));
    assert_eq!((post(&s, "cache/forget", r#"{"key":"a"}"#).0, post(&s, "cache/flush", "").0), (500, 500));
    s.cache = Some(Cache::new(Silent));
    let j = get(&s, "cache").1;
    assert_eq!((j["listed"].as_bool(), j["store"].as_str()), (Some(false), Some("CacheStore")));
    assert_eq!(said(&post(&s, "cache/flush", "")), "This store can't be emptied");
}

// --- Acting as an account ----------------------------------------------------------------------------------------------

fn cookie_of(r: &Response) -> String {
    r.header("Set-Cookie").unwrap().split(';').next().unwrap().to_string()
}

#[test]
fn acting_as_accounts_of_any_kind() {
    let dir = folder("people");
    let mut s = studio(&dir, Env::default());
    // An app that doesn't say which accounts it has: the id is taken as it is
    let r = s.handle_http(&request("POST", "impersonation/start", &[], r#"{"id":"é🫖 7"}"#.as_bytes()));
    assert_eq!((r.status, Json::parse(&r.body_string()).unwrap()["currentUser"]["id"].as_str()), (200, Some("é🫖 7")));
    let cookie = cookie_of(&r);
    let who = |s: &Studio, cookie: &str| Json::parse(&s.handle_http(&request("GET", "impersonation", &[("Cookie", cookie)], b"")).body_string()).unwrap();
    assert_eq!(who(&s, &cookie)["currentUser"]["id"].as_str(), Some("é🫖 7"));
    assert_eq!(who(&s, &format!("{cookie}x"))["isImpersonating"].as_bool(), Some(false), "somebody changed it");
    for id in [format!("\"{}\"", "x".repeat(201)), "\"a\\u0000b\"".into(), "\"a\\nb\"".into()] {
        assert_eq!(post(&s, "impersonation/start", &format!(r#"{{"id":{id}}}"#)).0, 404, "{id}");
    }
    assert_eq!(post(&s, "impersonation/start", r#"{"email":"ann@example.com"}"#).0, 404);

    // One that lists them, with ids that are numbers beyond what a browser can count
    s.people.list = Some(Arc::new(|| (0..60).map(|i| ConsoleUser { id: (9_007_199_254_740_993i64 + i).to_string(), name: format!("Ann {i} </script>"), email: format!("a{i}@example.com") }).collect()));
    let j = who(&s, "");
    assert_eq!((j["accounts"].as_array().unwrap().len(), j["accounts"][0]["id"].as_str(), &j["accounts"][0]["role"]), (50, Some("9007199254740993"), &Json::Null));
    assert_eq!(post(&s, "impersonation/start", r#"{"id":9007199254740994}"#).1["currentUser"]["name"].as_str(), Some("Ann 1 </script>"));
    assert_eq!(post(&s, "impersonation/start", r#"{"email":"A59@Example.com"}"#).1["currentUser"]["id"].as_str(), Some("9007199254741052"));
    assert_eq!(said(&post(&s, "impersonation/start", r#"{"id":"x"}"#)), "There is no account \"x\"");
    assert_eq!(said(&post(&s, "impersonation/start", r#"{"email":"x@y.z"}"#)), "There is no account \"x@y.z\"");

    let mut app = App::new();
    app.studio_key = None;
    s.app = Arc::new(app);
    assert_eq!(post(&s, "impersonation/start", r#"{"id":"9007199254740993"}"#).0, 409, "without a key there is no cookie to trust");
}

#[cfg(feature = "sqlite")]
#[test]
fn accounts_of_a_table() {
    let dir = folder("users table");
    let mut s = studio(&dir, Env::default());
    let db = database(&dir, "CREATE TABLE users (id INTEGER PRIMARY KEY, email TEXT, role TEXT, password_hash TEXT); INSERT INTO users VALUES (1, 'ann@example.com', 'admin', 'hush'), (2, NULL, NULL, 'hush')");
    s.people.db = Some(db.clone());
    let j = get(&s, "impersonation").1;
    assert_eq!(j["accounts"].to_json_string(), r#"[{"id":"1","name":null,"email":"ann@example.com","role":"admin"},{"id":"2","name":null,"email":null,"role":null}]"#);
    assert_eq!(post(&s, "impersonation/start", r#"{"id":1}"#).1["currentUser"]["email"].as_str(), Some("ann@example.com"));
    // Its account is deleted while somebody acts as it
    let r = s.handle_http(&request("POST", "impersonation/start", &[], br#"{"id":"2"}"#));
    db.exec("DELETE FROM users WHERE id = 2").unwrap();
    let j = Json::parse(&s.handle_http(&request("GET", "impersonation", &[("Cookie", &cookie_of(&r))], b"")).body_string()).unwrap();
    assert_eq!(j["currentUser"].to_json_string(), r#"{"id":"2","name":null,"email":null,"role":null}"#);
    db.exec("DROP TABLE users; CREATE TABLE users (name TEXT)").unwrap();
    assert_eq!(get(&s, "impersonation").1["accounts"].to_json_string(), "[]", "a table without ids has no accounts to be");
    // Accounts that can't be read aren't taken for none
    db.exec("DROP TABLE users").unwrap();
    s.people.auth = Some(crate::auth::AuthManager::with_database("0123456789abcdef0123456789abcdef", false, &db).unwrap());
    let act = |s: &Studio, who: &str| { let a = post(s, "impersonation/start", who); (a.0, said(&a).to_string()) };
    let nobody = |who: &str| (404, format!("There is no account {who}"));
    assert_eq!((act(&s, r#"{"id":"1"}"#), act(&s, r#"{"email":"a@b.c"}"#)), (nobody("\"1\""), nobody("\"a@b.c\"")));
    db.exec("ALTER TABLE users RENAME COLUMN password_hash TO away").unwrap();
    for who in [r#"{"id":"1"}"#, r#"{"email":"a@b.c"}"#] {
        assert_eq!(act(&s, who), (503, crate::admin::CLOSED.to_string()), "{who}");
    }
}

/// "Stop" also ends what the app itself began in its session, or else the session.
#[test]
fn stopping_ends_the_apps_own_session() {
    let dir = folder("sessions");
    let mut s = studio(&dir, Env::default());
    let mut auth = AuthManager::new("0123456789abcdef0123456789abcdef", false).unwrap();
    auth.password_rounds = 10_000;
    for (id, name) in [("1", "ann"), ("2", "bob")] {
        auth.create_user_with_password(id, &format!("{name}@example.com"), name, "coffee and tea", vec![]).unwrap();
    }
    s.people.auth = Some(auth.clone());
    let a = auth.clone();
    s.app.set_identity(Arc::new(move |r| a.user(r).map(|u| u.id)));
    let mut signed_in = Response::text(200, "");
    auth.login("1", false, &mut signed_in).unwrap();
    let cookie = cookie_of(&signed_in);
    let ask = |method: &str, action: &str| s.handle_http(&request(method, action, &[("Cookie", &cookie)], b""));
    let json = |r: &Response| Json::parse(&r.body_string()).unwrap();
    assert_eq!(json(&ask("GET", "impersonation"))["currentUser"]["name"].as_str(), Some("ann"));
    auth.impersonate(&request("GET", "", &[("Cookie", &cookie)], b""), "2").unwrap();
    let j = json(&ask("GET", "impersonation"));
    assert_eq!((j["currentUser"]["name"].as_str(), j["isImpersonating"].as_bool(), j["impersonatorId"].as_str()), (Some("bob"), Some(true), Some("1")));
    let j = json(&ask("POST", "impersonation/stop"));
    assert_eq!((j["currentUser"]["name"].as_str(), j["isImpersonating"].as_bool()), (Some("ann"), Some(false)));
    // Nobody is acted as any more: the button signs out
    let r = ask("POST", "impersonation/stop");
    assert_eq!((json(&r)["currentUser"].clone(), json(&r)["ok"].as_bool()), (Json::Null, Some(true)));
    assert_eq!(json(&ask("GET", "impersonation"))["currentUser"], Json::Null);
}

// --- Routes, services, problems ----------------------------------------------------------------------------------------

#[test]
fn services_and_middlewares() {
    let dir = folder("services");
    let mut s = studio(&dir, Env::default());
    let split = env("INTERNAL_SERVICE_KEY=0123456789abcdef0123456789abcdef\nLYN_SPLIT_SERVICES=reports=http://127.0.0.1:8081,http://127.0.0.1:8082\n");
    s.split = Some(Arc::new(Split::from_env(&split, &dir).unwrap()));
    s.functions = vec![
        Function { kind: "rpc", name: "total".into(), service: "reports".into(), guards: vec!["#[service(\"reports\")]".into(), "#[permission(\"see\")]".into()], params: vec!["of".into()], ..Default::default() },
        Function { kind: "admin", name: "hidden".into(), ..Default::default() },
    ];
    let j = get(&s, "services").1;
    assert_eq!(j["services"].to_json_string(), concat!(
        r#"[{"name":"reports","url":"http://127.0.0.1:8081/_lyn/rpc","replicas":2,"retries":1,"urls":["http://127.0.0.1:8081/_lyn/rpc","http://127.0.0.1:8082/_lyn/rpc"],"#,
        r#""prefixes":["total"],"timeoutSeconds":10,"signed":true}]"#
    ));
    let mut app = App::new();
    app.with_cors(Cors::default());
    s.app = Arc::new(app);
    let m = get(&s, "middlewares").1;
    assert_eq!(m["global"].to_json_string(), r#"["SecurityHeaders","Cors"]"#);
    assert_eq!(m["routes"].to_json_string(), r##"[{"kind":"rpc","method":"RPC","target":"total()","symbol":"total","middlewares":["#[service(\"reports\")]","#[permission(\"see\")]"],"protected":true}]"##);
    // A function whose file is gone since the build is still named
    let f = get(&s, "routes").1["serverFunctions"][0].clone();
    assert_eq!((f["signature"].as_str(), f["line"].as_i64(), f["params"].to_json_string().as_str()), (Some("total(of)"), Some(0), r#"[{"name":"of","type":"","optional":false}]"#));
    let split = env("INTERNAL_SERVICE_KEY=0123456789abcdef0123456789abcdef\nLYN_SERVICE=reports\n");
    s.split = Some(Arc::new(Split::from_env(&split, &dir).unwrap()));
    assert_eq!(get(&s, "services").1["self"].as_str(), Some("reports"));
}

#[test]
fn problems_of_the_project() {
    let dir = folder("problems");
    let s = studio(&dir, Env::default());
    fs::write(dir.join("ui/pages/index.lynrs"), "pub fn Index() -> Node {\r\n    return (<p>é🫖</b>);\r\n}\r\n").unwrap();
    let d = get(&s, "diagnostics").1;
    assert_eq!((d["files"].as_i64(), d["problems"][0]["file"].as_str(), d["problems"][0]["line"].as_i64()), (Some(1), Some("ui/pages/index.lynrs"), Some(2)), "{}", d.to_json_string());
    assert!(d["problems"][0]["message"].as_str().unwrap().starts_with("[LYNRS"));
    assert!(get(&s, "graph").0 == 200 && get(&s, "overview").1["filesCount"].as_i64() == Some(1), "the rest is still there");
    // lyn.json is broken since the app started
    for text in ["{", "[]", r#"{"sources":7,"pages":[],"port":"x","components":3}"#] {
        fs::write(dir.join("lyn.json"), text).unwrap();
        for action in ["overview", "routes", "graph", "diagnostics", "ui/catalog", "middlewares"] {
            assert_eq!(get(&s, action).0, 200, "{action} {text}");
        }
        assert_eq!(get(&s, "diagnostics").1["problems"][0]["file"].as_str(), Some("lyn.json"), "{text}");
        for (action, body) in [("ui/add", r#"{"name":"Modal"}"#), ("ui/crud", r#"{"model":"tea","fields":"name"}"#)] {
            let a = post(&s, action, body);
            assert!(a.0 == 422 && said(&a).contains("lyn.json:1:"), "{action} {text}: {}", said(&a));
        }
    }
    assert!(!dir.join("ui/components").exists() && !dir.join("app").exists(), "nothing goes by half of the settings");
    // One wrong key: the others count
    fs::write(dir.join("lyn.json"), r#"{"components":"ui/parts","port":"x"}"#).unwrap();
    assert_eq!(post(&s, "ui/add", r#"{"name":"Modal"}"#).1["path"].as_str(), Some("ui/parts/Modal.lynrs"));
    let d = get(&s, "diagnostics").1;
    assert!(d["problems"][0]["message"].as_str().unwrap().contains("\"port\" must be a number"), "{}", d.to_json_string());
}

/// "extension" in lyn.json: what the pages are told, and how the files that Studio writes are called.
#[test]
fn studio_writes_files_of_the_projects_extension() {
    let dir = folder("extension");
    fs::write(dir.join("lyn.json"), r#"{"extension":"lrs"}"#).unwrap();
    let s = studio(&dir, Env::default());
    assert_eq!(get(&s, "overview").1["framework"]["fileExt"].as_str(), Some(".lrs"));
    let added = |force: bool| post(&s, "ui/add", &format!(r#"{{"name":"Modal","force":{force}}}"#));
    assert_eq!(added(false).1["path"].as_str(), Some("ui/components/Modal.lrs"));
    fs::write(dir.join("ui/components/notes.lrs.txt"), "no source").unwrap();
    let catalog = get(&s, "ui/catalog").1;
    assert!(catalog["catalog"].as_array().unwrap().iter().any(|c| c["name"].as_str() == Some("Modal") && c["installed"].as_bool() == Some(true)));
    assert_eq!(catalog["files"].to_json_string(), r#"["ui/components/Modal.lrs"]"#);
    let b = post(&s, "ui/export", r#"{"file":"ui/components/Modal.lrs"}"#).1["bundle"].clone();
    assert_eq!(b["name"].as_str(), Some("Modal"));
    assert_eq!(post(&s, "ui/export", r#"{"file":"ui/components/notes.lrs.txt"}"#).0, 404);
    // The project changes its mind: the component stays in its one file
    fs::write(dir.join("lyn.json"), "{}").unwrap();
    assert_eq!(get(&s, "overview").1["framework"]["fileExt"].as_str(), Some(".lynrs"));
    assert!(added(false).0 == 422 && added(true).1["path"].as_str() == Some("ui/components/Modal.lrs") && !dir.join("ui/components/Modal.lynrs").exists());
    let install = post(&s, "ui/install", &Json::from_pairs([("bundle", Json::from(b.to_json_string())), ("force", Json::Bool(true))]).to_json_string());
    assert_eq!(install.1["path"].as_str(), Some("ui/components/Modal.lrs"), "{}", said(&install));
    fs::write(dir.join("lyn.json"), r#"{"extension":"rs"}"#).unwrap();
    assert_eq!(get(&s, "overview").1["framework"]["fileExt"].as_str(), Some(".lynrs"), "a wrong one: the default");
    assert!(get(&s, "diagnostics").1["problems"][0]["message"].as_str().unwrap().contains("\"extension\" must be \"lynrs\" or \"lrs\""));
}

// --- UI kit ------------------------------------------------------------------------------------------------------------

#[test]
fn components_are_added_once_and_only_here() {
    let dir = folder("ui kit");
    let s = studio(&dir, Env::default());
    // Two clicks at once
    let mut both = std::thread::scope(|t| {
        let both: Vec<_> = (0..2).map(|_| t.spawn(|| post(&s, "ui/add", r#"{"name":"Pagination"}"#).0)).collect();
        both.into_iter().map(|b| b.join().unwrap()).collect::<Vec<_>>()
    });
    both.sort_unstable();
    assert_eq!(both, [200, 422]);
    assert!(said(&post(&s, "ui/add", r#"{"name":"pagination"}"#)).contains("already there"));
    assert_eq!(post(&s, "ui/add", r#"{"name":"Pagination","force":"1"}"#).1["path"].as_str(), Some("ui/components/Pagination.lynrs"));
    assert!(get(&s, "ui/catalog").1["catalog"].as_array().unwrap().iter().any(|c| c["name"].as_str() == Some("Pagination") && c["installed"].as_bool() == Some(true)));
    for name in ["../Pagination", "/etc/passwd", "Pagination\\u0000", "é🫖"] {
        let a = post(&s, "ui/add", &format!(r#"{{"name":"{name}"}}"#));
        assert!(a.0 == 422 && said(&a).contains("Unknown UI Kit component"), "{name}: {}", said(&a));
    }
    // What isn't a file of the project's sources isn't given away
    fs::write(dir.join("secret.lynrs"), "pub fn Secret() -> Node { return (<p>x</p>); }").unwrap();
    for file in ["secret.lynrs", "/etc/passwd", "ui/../secret.lynrs", "..\\\\secret.lynrs", "ui/components/Nothing.lynrs", "lyn.json"] {
        let a = post(&s, "ui/export", &format!(r#"{{"file":"{file}"}}"#));
        assert!(matches!(a.0, 400 | 404), "{file}: {}", a.1.to_json_string());
    }
    #[cfg(unix)]
    {
        std::os::unix::fs::symlink("/etc/hosts", dir.join("ui/components/Hosts.lynrs")).unwrap();
        assert_eq!(post(&s, "ui/export", r#"{"file":"ui/components/Hosts.lynrs"}"#).0, 404, "a link to elsewhere");
    }
    // A file with Windows line ends and a name of its own
    fs::write(dir.join("ui/components/tea.lynrs"), "pub fn Tea() -> Node {\r\n    return (<p>\"é\" 🫖</p>);\r\n}\r\n").unwrap();
    let b = post(&s, "ui/export", r#"{"file":"/ui/components/tea.lynrs","name":"Tea","author":"Ann \"é\" </script>"}"#).1["bundle"].clone();
    assert_eq!((b["name"].as_str(), b["author"].as_str(), b["components"].to_json_string().as_str()), (Some("Tea"), Some("Ann \"é\" </script>"), r#"["Tea"]"#));
    fs::write(dir.join("ui/pages/index.lynrs"), "pub fn helper() {}").unwrap();
    assert!(said(&post(&s, "ui/export", r#"{"file":"ui/pages/index.lynrs"}"#)).contains("has no component"));
    fs::remove_file(dir.join("ui/components/tea.lynrs")).unwrap();
    let install = |b: &Json, force: bool| post(&s, "ui/install", &Json::from_pairs([("bundle", Json::from(b.to_json_string())), ("force", Json::Bool(force))]).to_json_string());
    assert_eq!(install(&b, false).1["path"].as_str(), Some("ui/components/Tea.lynrs"));
    assert!(fs::read_to_string(dir.join("ui/components/Tea.lynrs")).unwrap().contains("🫖</p>);\r\n"), "as it was");
    assert_eq!((install(&b, false).0, install(&b, true).0), (422, 200));
    for bad in ["nope", "{}", "[]", r#"{"schema":"lyn-ui/v1"}"#, r#"{"schema":"lyn-ui/v1","name":"A"}"#] {
        assert_eq!(post(&s, "ui/install", &Json::from_pairs([("bundle", Json::from(bad))]).to_json_string()).0, 422, "{bad}");
    }
    // Folders of lyn.json that aren't the project's
    for to in ["../elsewhere", "/tmp", "ui/../.."] {
        fs::write(dir.join("lyn.json"), Json::from_pairs([("components", Json::from(to))]).to_json_string()).unwrap();
        assert!(said(&post(&s, "ui/add", r#"{"name":"Modal"}"#)).contains("is not a folder of the project"), "{to}");
        assert!(said(&install(&b, true)).contains("is not a folder of the project"), "{to}");
    }
}

#[cfg(unix)]
#[test]
fn a_project_that_cant_be_written() {
    use std::os::unix::fs::PermissionsExt;
    let dir = folder("read only");
    fs::create_dir_all(dir.join("ui/components")).unwrap();
    fs::write(dir.join("lyn.json"), "{}").unwrap();
    let mode = |m: u32| ["ui/components", "ui/pages", "ui", ""].iter().for_each(|d| fs::set_permissions(dir.join(d), fs::Permissions::from_mode(m)).unwrap());
    mode(0o555);
    if fs::write(dir.join("ui/components/x"), "").is_err() {
        // (root may write everywhere)
        let s = studio(&dir, Env::default());
        for (action, body) in [("ui/add", r#"{"name":"Modal"}"#), ("ui/add", r#"{"name":"Modal","force":true}"#), ("ui/crud", r#"{"model":"tea","fields":"name"}"#)] {
            let a = post(&s, action, body);
            assert!(a.0 == 500 && !said(&a).is_empty(), "{action}: {}", a.1.to_json_string());
        }
        assert_eq!(get(&s, "overview").0, 200);
    }
    mode(0o755);
    assert_eq!(fs::read_dir(dir.join("ui/components")).unwrap().count(), 0, "nothing was half written");
}

#[cfg(feature = "sqlite")]
#[test]
fn pages_for_tables() {
    let dir = folder("crud");
    fs::write(dir.join("lyn.json"), "{\n}\n").unwrap();
    let s = studio(&dir, Env::default());
    let a = post(&s, "ui/crud", r#"{"model":"OrderItem","fields":"title:string:nullable, price:float\nin_stock:bool","virtual":1,"auth":true}"#);
    assert_eq!(a.0, 200, "{}", a.1.to_json_string());
    let j = a.1;
    assert_eq!((j["path"].as_str(), j["table"].as_str(), j["route"].as_str(), j["mode"].as_str(), j["component"].as_str()), (Some("ui/pages/order_item.lynrs"), Some("order_items"), Some("/order_item"), Some("VirtualList"), Some("OrderItemPage")));
    let page = fs::read_to_string(dir.join("ui/pages/order_item.lynrs")).unwrap();
    assert!(page.contains("#[auth]") && page.contains(".take(50)") && page.contains("LIMIT 10000"), "{page}");
    assert_eq!(get(&s, "diagnostics").1["problems"].to_json_string(), "[]");
    assert!(fs::read_to_string(dir.join("lyn.json")).unwrap().contains("\"bootstrap\": \"app/boot.rs\"") && dir.join("app/boot.rs").is_file());
    assert_eq!(post(&s, "ui/crud", r#"{"model":"order_item","fields":"title"}"#).0, 422, "it is there already");
    let mut both = std::thread::scope(|t| {
        let both: Vec<_> = (0..2).map(|_| t.spawn(|| post(&s, "ui/crud", r#"{"model":"spoon","fields":"name"}"#).0)).collect();
        both.into_iter().map(|b| b.join().unwrap()).collect::<Vec<_>>()
    });
    both.sort_unstable();
    assert_eq!((both, fs::read_dir(dir.join("database/migrations")).unwrap().flatten().filter(|e| e.file_name().to_string_lossy().contains("spoons")).count()), (vec![200, 422], 1), "two clicks at once");
    let many = |n: usize| Json::from_pairs([("model", Json::from("fork")), ("fields", Json::from((0..n).map(|i| format!("f{i}")).collect::<Vec<_>>().join("\n")))]).to_json_string();
    assert!(said(&post(&s, "ui/crud", &many(201))).contains("a page for 201 fields: 200 is the most"));
    assert_eq!(post(&s, "ui/crud", &many(200)).0, 200);
    // Of a Windows editor, and one that says that there is no setup
    fs::remove_dir_all(dir.join("app")).unwrap();
    fs::write(dir.join("lyn.json"), "\u{feff}{\r\n  \"port\": 81,\r\n  \"bootstrap\": null\r\n}").unwrap();
    assert!(said(&post(&s, "ui/crud", r#"{"model":"tea","fields":"name"}"#)).contains("write \"bootstrap\": \"app/boot.rs\" there"));
    assert!(!dir.join("app").exists() && !dir.join("ui/pages/tea.lynrs").exists());
    fs::write(dir.join("lyn.json"), "\u{feff}{\r\n  \"port\": 81\r\n}").unwrap();
    assert_eq!(post(&s, "ui/crud", r#"{"model":"coffee","fields":"name"}"#).0, 200);
    let c = LynConfig::load(&dir);
    assert!(c.bootstrap.as_deref() == Some("app/boot.rs") && c.port == Some(81) && c.problems.is_empty(), "{c:?}");
    // A setup that lyn.json doesn't name isn't written over
    fs::write(dir.join("lyn.json"), "{}").unwrap();
    let a = post(&s, "ui/crud", r#"{"model":"tea","fields":"name"}"#);
    assert!(a.0 == 422 && said(&a).contains("app/boot.rs is there, and lyn.json doesn't name it") && !dir.join("ui/pages/tea.lynrs").exists(), "{}", said(&a));
    for (model, fields) in [("../x", "a"), ("é", "a"), ("x y; DROP", "a"), ("tea", "a:image"), ("tea", "id"), ("tea", "a a"), ("tea", "é")] {
        let a = post(&s, "ui/crud", &Json::from_pairs([("model", Json::from(model)), ("fields", Json::from(fields))]).to_json_string());
        assert!(a.0 == 422 && !said(&a).is_empty(), "{model} {fields}: {}", a.1.to_json_string());
    }
}

// --- Components of others ----------------------------------------------------------------------------------------------

const SHA: &str = "0123456789abcdef0123456789abcdef01234567";
const CARD: &str = "pub fn Card(title: &str) -> Node {\n    return (<p class=\"card\">{title}</p>);\n}\n";

fn github(s: &mut Studio, answer: impl Fn(&str) -> Result<(u16, String), String> + Send + Sync + 'static) {
    s.remote = RemoteRegistry::default().with_client(OutboundClient::with_mock(move |r| answer(&r.url).map(|(status, body)| OutboundResponse { status, headers: vec![], body: body.into_bytes() })));
}

fn shop(url: &str) -> Result<(u16, String), String> {
    let found = |t: &str| Ok((200, t.to_string()));
    match url {
        u if u.contains("/commits/") => found(&format!(r#"{{"sha":"{SHA}"}}"#)),
        u if u.ends_with("/registry.json") => found(r#"{"components":[{"name":"Card","file":"x/Card.lynrs","demo":"x/Demo.lynrs","docs":"x/README.md","category":"Data"},{"name":"é🫖 </script>","file":"x/odd.lynrs"}]}"#),
        u if u.ends_with("/x/Card.lynrs") => found(CARD),
        u if u.ends_with("/x/None.lynrs") => found("pub fn Other() -> Node { return (<p>x</p>); }"),
        u if u.ends_with("/x/README.md") => found("# Card é"),
        _ => Ok((404, String::new())),
    }
}

#[test]
fn components_of_a_repository() {
    let dir = folder("remote");
    let mut s = studio(&dir, Env::default());
    github(&mut s, shop);
    let l = get(&s, "ui/remote").1;
    for k in ["repo", "branch", "commit", "source", "empty", "cached", "categories", "tags", "items", "componentsDir", "componentsNamespace"] {
        assert!(l.get(k).is_some(), "{k}");
    }
    assert_eq!((l["repo"].as_str(), l["branch"].as_str(), l["commit"].as_str(), l["items"][0]["installed"].as_bool()), (Some("lynjsx/rust-components"), Some("main"), Some(SHA), Some(false)));
    let p = get(&s, "ui/remote/preview?file=x/Card.lynrs&repo=ann/teas&branch=next").1;
    assert_eq!((p["kind"].as_str(), p["source"].as_str(), p["repo"].as_str(), p["branch"].as_str(), &p["bundle"]), (Some("lyn"), Some(CARD), Some("ann/teas"), Some("next"), &Json::Null));
    assert_eq!(get(&s, "ui/remote/preview?file=x/README.md").1["kind"].as_str(), Some("markdown"));
    assert_eq!((get(&s, "ui/remote/preview").0, get(&s, "ui/remote/preview?file=../../x.lynrs").0, get(&s, "ui/remote?repo=a").0), (400, 422, 422));

    let a = post(&s, "ui/remote/install", &format!(r#"{{"file":"x/Card.lynrs","commit":"{SHA}"}}"#));
    assert_eq!((a.0, a.1["path"].as_str(), a.1["commit"].as_str(), a.1["sha256"].as_str().map(str::len)), (200, Some("ui/components/Card.lynrs"), Some(SHA), Some(64)));
    assert_eq!(get(&s, "ui/remote?refresh=1").1["items"][0]["installed"].as_bool(), Some(true));
    assert_eq!(post(&s, "ui/remote/install", r#"{"file":"x/Card.lynrs"}"#).0, 422, "it is there");
    assert_eq!(post(&s, "ui/remote/install", r#"{"file":"x/Card.lynrs","force":true}"#).0, 200);
    assert_eq!(post(&s, "ui/remote/install", r#"{"file":"x/README.md"}"#).0, 422);
    let demo = |q: &str| s.handle_http(&request("GET", &format!("ui/remote/demo?{q}"), &[("Sec-Fetch-Site", "same-origin")], b""));
    assert_eq!((demo("file=x/Card.lynrs").status, demo("demo=x/Demo.lynrs").status, demo("file=x/gone.lynrs&demo=x/Card.lynrs").status), (400, 400, 500));
    let r = demo("file=x/Card.lynrs&demo=x/None.lynrs");
    assert!(r.status == 500 && r.body_string().contains("no component `Demo`") && r.header("Content-Type").unwrap().starts_with("text/plain"), "{}", r.body_string());
    fs::write(dir.join("lyn-ui.lock.json"), "broken").unwrap();
    assert!(said(&post(&s, "ui/remote/install", r#"{"file":"x/Card.lynrs","force":true}"#)).contains("not a Lyn UI lock file"));
    assert_eq!(fs::read_to_string(dir.join("lyn-ui.lock.json")).unwrap(), "broken", "it is never written over");
}

#[test]
fn github_is_away_or_says_something_else() {
    let dir = folder("away");
    let mut s = studio(&dir, Env::default());
    let mut ask = |answer: Result<(u16, &'static str), &'static str>| {
        github(&mut s, move |_| answer.map(|(n, b)| (n, b.to_string())).map_err(str::to_string));
        let all = [get(&s, "ui/remote?refresh=1"), get(&s, "ui/remote/preview?file=x/Card.lynrs"), post(&s, "ui/remote/install", r#"{"file":"x/Card.lynrs"}"#)];
        for a in &all {
            assert_eq!(a.0, 500, "{answer:?}: {}", a.1.to_json_string());
        }
        assert!(!dir.join("ui/components").exists() && !dir.join("lyn-ui.lock.json").exists(), "nothing was written");
        said(&all[0]).to_string()
    };
    assert!(ask(Err("connection refused")).contains("connection refused"));
    assert!(ask(Ok((403, r#"{"message":"API rate limit exceeded"}"#))).contains("HTTP 403"));
    assert!(ask(Ok((502, "<html>"))).contains("HTTP 502"));
    assert!(ask(Ok((200, "not JSON"))).contains("Could not resolve"));
    assert!(ask(Ok((200, r#"{"sha":"../../etc"}"#))).contains("Could not resolve"));
    // The commit is known, and the rest is junk
    github(&mut s, |u| Ok((200, if u.contains("/commits/") { format!(r#"{{"sha":"{SHA}"}}"#) } else { "[[[".into() })));
    let a = get(&s, "ui/remote?refresh=1");
    assert!(a.0 == 500 && said(&a).contains("can't be read"), "{}", said(&a));
    assert_eq!(post(&s, "ui/remote/install", r#"{"file":"x/Card.lynrs"}"#).0, 422);
    github(&mut s, |u| Ok(if u.contains("/commits/") { (200, format!(r#"{{"sha":"{SHA}"}}"#)) } else { (429, "".into()) }));
    assert!(said(&get(&s, "ui/remote?refresh=1")).contains("HTTP 429") && said(&get(&s, "ui/remote/preview?file=x/a.lynrs")).contains("HTTP 429"));
}

// --- Activity ----------------------------------------------------------------------------------------------------------

fn text_of(j: &Json) -> String {
    j.as_str().unwrap_or_default().to_string()
}

#[test]
fn who_may_ask_for_activity() {
    let dir = folder("activity guards");
    let mut s = studio(&dir, Env::default());
    // An app without them: the sections aren't listed, and their actions aren't known
    for (action, body) in [("live", None), ("schedules", None), ("live/send", Some(r#"{"channel":"a"}"#)), ("schedules/run", Some(r#"{"id":"0:a"}"#))] {
        let a = body.map_or_else(|| get(&s, action), |b| post(&s, action, b));
        assert_eq!((a.0, said(&a)), (404, "Unknown studio endpoint"), "{action}");
    }
    let listed = |s: &Studio, f: &str| get(s, "overview").1["features"].as_array().unwrap().iter().any(|x| x.as_str() == Some(f));
    assert!(!listed(&s, "activity.live") && !listed(&s, "activity.schedules") && listed(&s, "activity.mail") && listed(&s, "diagnostics.files"));
    s.live = Some(LiveHub::new());
    s.use_schedule(&crate::schedule::Scheduler::new());
    assert!(listed(&s, "activity.live") && listed(&s, "activity.schedules"));
    // (one that has no name for its connection, no workflows and no traces)
    for f in ["db.connections", "activity.workflows", "activity.traces"] {
        assert!(!listed(&s, f));
    }
    for action in ["db/connections", "workflows", "workflows/run?id=1", "traces", "traces/trace?id=1", "nothing"] {
        assert_eq!(get(&s, action).0, 404, "{action}");
    }

    let ask = |method: &str, action: &str, headers: &[(&str, &str)]| s.handle_http(&request(method, action, headers, b"")).status;
    for action in ["live", "mail", "mail/message?id=1"] {
        assert_eq!(ask("GET", action, &[("X-Lyn-Studio", "")]), 403, "{action}");
        assert_eq!(ask("GET", action, &[("Sec-Fetch-Site", "cross-site")]), 403, "{action}");
    }
    assert_eq!((ask("GET", "live", &[]), ask("GET", "mail", &[]), ask("GET", "mail/message?id=1", &[]), ask("GET", "schedules", &[("X-Lyn-Studio", "")])), (200, 200, 404, 200));
    for action in ["live/send", "schedules/run", "mail/clear"] {
        assert_eq!(ask("GET", action, &[]), 405, "{action}");
        assert_eq!(ask("POST", action, &[("X-Lyn-Studio", "")]), 403, "{action}");
        assert_eq!(ask("POST", action, &[("Sec-Fetch-Site", "same-site")]), 403, "{action}");
    }
    assert_eq!(ask("POST", "mail/clear", &[]), 200);
    for (action, body, status, error) in [
        ("live/send", "{}", 400, "A channel is required"),
        ("live/send", r#"{"channel":" "}"#, 400, "A channel is required"),
        ("live/send", r#"{"channel":["a"]}"#, 422, "\"channel\" must be text"),
        ("live/send", r#"{"channel":"a","payload":{"a":1}}"#, 422, "\"payload\" must be text"),
        ("schedules/run", "{}", 400, "An id is required"),
        ("schedules/run", r#"{"id":[1]}"#, 422, "\"id\" must be an id: a whole number or text"),
        ("schedules/run", r#"{"id":0}"#, 404, "No task has this id"),
    ] {
        let a = post(&s, action, body);
        assert_eq!((a.0, said(&a)), (status, error), "{action} {body}");
    }
    let a = get(&s, "mail/message");
    assert_eq!((a.0, said(&a)), (400, "An id is required"));
}

#[test]
fn live_events_in_memory() {
    let dir = folder("live");
    let mut s = studio(&dir, Env::default());
    let hub = LiveHub::new();
    s.live = Some(hub.clone());
    assert_eq!(get(&s, "live").1.to_json_string(), r#"{"transport":"memory","scope":"process","history":"all","payloads":true,"error":null,"channels":[],"events":[]}"#);
    hub.channel("orders", |_, _| true);
    hub.channel("job:*", |_, _| true);
    hub.channel("orders", |_, _| false);
    let send = |channel: &str, payload: &str| post(&s, "live/send", &Json::from_pairs([("channel", Json::from(channel)), ("payload", Json::from(payload))]).to_json_string());
    let newest = || get(&s, "live").1["events"][0].clone();
    assert_eq!(send(" job:17 ", " {\"n\": 9007199254740993, \"b\":\"</script>\\u0000\"}\n"), (200, Json::from_pairs([("ok", Json::Bool(true)), ("registered", Json::Bool(true))])));
    assert_eq!((text_of(&newest()["channel"]), text_of(&newest()["payload"])), ("job:17".into(), "{\"n\":9007199254740993,\"b\":\"</script>\\u0000\"}".into()));
    assert!(newest()["event"].is_null() && newest()["createdAt"].is_null());
    assert_eq!(send("nobody", "").1["registered"].as_bool(), Some(false));
    for empty in ["", " \r\n\t", "null"] {
        send("orders", empty);
        assert_eq!(text_of(&newest()["payload"]), "null");
    }
    assert_eq!(send("orders", "9223372036854775807").0, 200);
    assert_eq!(text_of(&newest()["payload"]), "9223372036854775807");
    let depth = |n: usize| format!("{}{}", "[".repeat(n), "]".repeat(n));
    assert_eq!(send("orders", &depth(50)).0, 200);
    for bad in ["{", "nope", "1e400", "[1e999]", "{\"a\":-1e400}", "1 2", &depth(500)] {
        let a = send("orders", bad);
        assert_eq!((a.0, said(&a)), (422, "\"payload\" isn't valid JSON"), "{bad}");
    }
    // 64 KiB, and one byte more, which isn't even read
    assert_eq!(send("orders", &format!("\"{}\"", "x".repeat(65_534))).0, 200);
    let a = send("orders", &"{".repeat(65_537));
    assert_eq!((a.0, said(&a)), (422, "\"payload\" is longer than 64 KiB"));
    // 9 KiB are cut, at a whole letter
    send("orders", &format!("\"{}\"", "é".repeat(4600)));
    let shown = text_of(&newest()["payload"]);
    assert!(shown.ends_with("é…") && (8190..=8195).contains(&shown.len()), "{}", shown.len());
    for (channel, error) in [("job:*", "\"job:*\" stands for many channels: write the name of one".to_string()), ("*", "\"*\" stands for many channels: write the name of one".into())] {
        let a = send(channel, "");
        assert_eq!((a.0, said(&a)), (422, error.as_str()));
    }
    for i in 0..60 {
        hub.publish(&format!("other:{i}"), Json::Int(i));
    }
    let l = get(&s, "live").1;
    let of = |k: &str, f: &str| l[k].as_array().unwrap().iter().map(|e| text_of(&e[f])).collect::<Vec<_>>();
    assert_eq!((of("events", "payload").len(), of("events", "payload")[0].as_str(), of("events", "payload")[49].as_str()), (50, "59", "10"));
    let names = of("channels", "name");
    assert_eq!(names[..4], ["orders", "job:*", "other:59", "other:58"], "as registered, then by the latest event");
    assert!(names.contains(&"job:17".into()) && names.contains(&"nobody".into()) && names.len() == 2 + 60 + 2);
    let patterns: Vec<bool> = l["channels"].as_array().unwrap().iter().map(|c| c["pattern"].as_bool().unwrap()).collect();
    assert_eq!(patterns.iter().filter(|p| **p).count(), 1);
    for i in 0..300 {
        hub.publish(&format!("more:{i}"), Json::Null);
    }
    assert_eq!(get(&s, "live").1["channels"].as_array().unwrap().len(), 200);
}

#[cfg(feature = "sqlite")]
#[test]
fn live_events_in_a_database() {
    let dir = folder("live db");
    let mut s = studio(&dir, Env::default());
    let (db, hub) = (database(&dir, ""), LiveHub::new());
    hub.use_database(&db).unwrap();
    s.live = Some(hub);
    assert_eq!(post(&s, "live/send", r#"{"channel":"a","payload":"{\"b\":1,\"a\":2}"}"#).0, 200);
    db.execute("INSERT INTO _lyn_live (channel, payload) VALUES ('odd', 'not { JSON'), ('long', ?)", &[format!("\"{}\"", "é".repeat(9000)).into()]).unwrap();
    let l = get(&s, "live").1;
    assert_eq!((l["transport"].as_str(), l["scope"].as_str()), (Some("database"), Some("shared")));
    assert!(text_of(&l["events"][0]["payload"]).ends_with('…') && text_of(&l["events"][0]["payload"]).len() <= 8195);
    assert_eq!((text_of(&l["events"][1]["payload"]).as_str(), text_of(&l["events"][2]["payload"]).as_str()), ("not { JSON", r#"{"b":1,"a":2}"#), "its own text");
    assert_eq!(l["channels"].as_array().unwrap().iter().map(|c| text_of(&c["name"])).collect::<Vec<_>>(), ["long", "odd", "a"]);
    // No table: no events, and none is made. One that can't be read: a read says so, and sending fails
    db.exec("DROP TABLE _lyn_live").unwrap();
    assert_eq!(get(&s, "live").1["events"].to_json_string(), "[]");
    assert!(!db.list_tables().unwrap().contains(&"_lyn_live".to_string()));
    let a = post(&s, "live/send", r#"{"channel":"a"}"#);
    assert!(a.0 == 500 && said(&a).contains("no such table"), "{}", said(&a));
    db.exec("CREATE TABLE _lyn_live (id INTEGER PRIMARY KEY)").unwrap();
    let a = get(&s, "live");
    assert!(a.0 == 200 && a.1["events"].is_null() && text_of(&a.1["error"]).contains("channel"), "{}", a.1.to_json_string());
}

#[test]
fn a_store_of_live_events_that_is_down() {
    let dir = folder("live down");
    let mut s = studio(&dir, Env::default());
    let hub = LiveHub::new();
    hub.channel("orders", |_, _| true);
    let closed = std::net::TcpListener::bind("127.0.0.1:0").unwrap().local_addr().unwrap().port();
    hub.use_redis(crate::cache::RedisClient::new(format!("127.0.0.1:{closed}")));
    s.live = Some(hub.clone());
    let l = get(&s, "live");
    assert_eq!((l.0, l.1["transport"].as_str(), l.1["events"].is_null(), l.1["channels"][0]["name"].as_str()), (200, Some("redis"), true, Some("orders")));
    assert!(!text_of(&l.1["error"]).is_empty());
    let a = post(&s, "live/send", r#"{"channel":"orders"}"#);
    assert_eq!(a.0, 500);
    assert!(![said(&a), &l.1.to_json_string()].iter().any(|t| t.contains("S3cr")));
    // (a page asks again from where it was)
    assert_eq!(hub.handle_http(&crate::Request::new("GET", "/_lyn/live?channels=orders&since=7")).body_string(), r#"{"cursor":7,"events":[]}"#);
    // A hub that refuses, or is away: the app doesn't notice, and Studio says so
    for (answer, says) in [(Ok(500), "the Mercure hub answered with the status 500"), (Err("no answer from hub:S3cr/et@1@hub.test"), "the Mercure hub: no answer from ••••••••@hub.test"), (Ok(200), "")] {
        let to = OutboundClient::with_mock(move |_| answer.map(|status| OutboundResponse { status, headers: vec![], body: vec![] }).map_err(str::to_string));
        hub.use_mercure("https://hub.test/", "jwt", to);
        let a = post(&s, "live/send", r#"{"channel":"orders"}"#);
        if says.is_empty() { assert_eq!(a.0, 200) } else { assert_eq!((a.0, said(&a)), (500, says)) }
        assert!(hub.publish("orders", Json::Null) > 0);
    }
    let l = get(&s, "live").1;
    assert_eq!((l["transport"].as_str(), l["scope"].as_str(), l["events"].as_array().unwrap().len()), (Some("mercure"), Some("process"), 6));
}

#[cfg(unix)]
#[test]
fn tasks_and_mails_of_an_app() {
    use crate::mail::Message;
    let dir = folder("tasks");
    let mut s = studio(&dir, Env::default());
    let tasks = crate::schedule::Scheduler::new();
    tasks.daily_at("clean-up", 3, 0, || Ok(()));
    tasks.call("never", "0 0 31 2 *", false, || Err("no answer from redis://app:S3cr/et@1@host".into())).unwrap();
    tasks.daily_at("midnight", 24, 0, || Ok(()));
    tasks.call("not a cron", "every day", false, || Ok(())).unwrap();
    s.use_schedule(&tasks);
    let l = get(&s, "schedules").1;
    assert_eq!((l["scope"].as_str(), l["tasks"].as_array().unwrap().len()), (Some("shared"), 4));
    for (i, when, why) in [(2, "0 24 * * *", "Cron value 24 out of bounds 0..=23"), (3, "every day", "Cron expression 'every day' must have exactly 5 fields")] {
        let t = &l["tasks"][i];
        assert_eq!((t["expression"].as_str(), t["problem"].as_str(), t["nextRun"].is_null()), (Some(when), Some(why), true));
    }
    let t = &l["tasks"][0];
    assert_eq!((t["id"].as_str(), t["name"].as_str(), t["expression"].as_str(), t["timezone"].as_str(), t["running"].as_bool()), (Some("0:clean-up"), Some("clean-up"), Some("0 3 * * *"), Some("UTC"), Some(false)));
    let next = t["nextRun"].as_i64().unwrap();
    assert!(next % 86_400 == 10_800 && (1..=86_400).contains(&(next - now_unix() as i64)), "{next}");
    assert!(["description", "problem", "lastRun"].iter().all(|k| t[*k].is_null()) && l["tasks"][1]["nextRun"].is_null());
    let run = |id: &str| post(&s, "schedules/run", &Json::from_pairs([("id", Json::from(id))]).to_json_string());
    assert_eq!(run("0:clean-up").1["status"].as_str(), Some("ran"));
    assert_eq!(run("2:midnight").1["status"].as_str(), Some("ran"));
    let a = run("1:never");
    assert_eq!((a.0, a.1["status"].as_str(), said(&a)), (200, Some("failed"), "no answer from redis://••••••••@host"));
    assert_eq!(run("1:clean-up").0, 404);

    // Mail: what is kept is listed without its text, and shown one by one
    assert_eq!(get(&s, "mail").1.to_json_string(), r#"{"scope":"shared","messages":[]}"#);
    let mut m = Message::new("Shop <shop@lyn.test>", "Ann <ann@lyn.test>", "Your order").text("Hello").html("<p>Hi</p>").attach("a.txt", "text/plain", b"INSIDE".to_vec());
    m.cc = vec!["bo@lyn.test".into()];
    s.activity.add_mail(&m, "smtp", "sent", std::time::SystemTime::now(), None, &[("Date".into(), "x".into())]);
    let l = get(&s, "mail").1;
    let one = &l["messages"][0];
    assert_eq!((one["subject"].as_str(), one["recipients"].as_i64(), one["to"][0].as_str(), one["status"].as_str(), one.get("text")), (Some("Your order"), Some(2), Some("Ann <ann@lyn.test>"), Some("sent"), None));
    let id = text_of(&one["id"]);
    let got = get(&s, &format!("mail/message?id={id}")).1;
    assert_eq!((got["id"].as_str(), got["text"].as_str(), got["html"].as_str(), got["attachments"].to_json_string().as_str()), (Some(id.as_str()), Some("Hello"), Some("<p>Hi</p>"), r#"[{"name":"a.txt","type":"text/plain","bytes":6}]"#));
    assert!(!got.to_json_string().contains("INSIDE"));
    for other in ["../../.env", "0", "%2e%2e%2fon", &format!("{id}.json"), &format!("../mail/{id}")] {
        let a = get(&s, &format!("mail/message?id={other}"));
        assert_eq!((a.0, said(&a)), (404, "This mail is no longer kept"), "{other}");
    }
    assert_eq!(post(&s, "mail/clear", "").1.to_json_string(), r#"{"ok":true}"#);
    assert_eq!(get(&s, &format!("mail/message?id={id}")).0, 404);
}

// --- The connection, and a database that can't be reached --------------------------------------------------------------

#[cfg(feature = "sqlite")]
#[test]
fn another_connection_than_the_one_there_is() {
    let dir = folder("connections");
    let mut s = studio(&dir, Env::default());
    s.db = Some(database(&dir, "CREATE TABLE teas (id INTEGER)"));
    let ask = |s: &Studio, action: &str, name: Json| match action {
        "db/tables" | "db/rows" | "migrations" => get(s, &format!("{action}?table=teas&connection={}", crate::native::rt::url_encode(&name.to_string_value()))),
        _ => post(s, action, &Json::from_pairs([("sql", Json::from("SELECT 1")), ("connection", name)]).to_json_string()),
    };
    let long = "é".repeat(150);
    for action in ["db/tables", "db/rows", "db/query", "migrations", "migrations/run", "migrations/rollback"] {
        for usual in [Json::Null, Json::from(""), Json::from("default")] {
            assert_eq!(ask(&s, action, usual.clone()).0, 200, "{action} {usual:?}");
        }
        for other in ["reports", "Default", " default", "main", "<b>\"", &long] {
            let a = ask(&s, action, Json::from(other));
            assert_eq!((a.0, said(&a).to_string()), (404, format!("No connection is called \"{}\"", other.chars().take(100).collect::<String>())), "{action}");
        }
    }
    for action in ["db/query", "migrations/run", "migrations/rollback"] {
        for wrong in ["[\"default\"]", "{\"a\":1}", "true"] {
            let a = post(&s, action, &format!("{{\"connection\":{wrong}}}"));
            assert_eq!((a.0, said(&a)), (422, "\"connection\" must be text"), "{action} {wrong}");
        }
    }
    // (a change doesn't look at the address, and a name that isn't there is said before anything else)
    assert_eq!(s.handle_http(&request("POST", "db/query?connection=reports", &[], br#"{"sql":"SELECT 1"}"#)).status, 200);
    let a = post(&s, "db/query", r#"{"connection":"reports"}"#);
    assert_eq!(a.0, 404);
    s.db = None;
    assert_eq!(post(&s, "migrations/run", r#"{"connection":"reports"}"#).0, 404);
}

#[cfg(feature = "sqlite")]
#[test]
fn a_database_that_cant_be_reached() {
    let dir = folder("down");
    let s = studio(&dir, Env::default());
    fs::create_dir_all(dir.join("database")).unwrap();
    let file = dir.join("database/app.sqlite");
    fs::write(&file, "this isn't a database, however long it is looked at ".repeat(40)).unwrap();
    let o = get(&s, "overview");
    assert_eq!((o.0, o.1["dbConnected"].as_bool(), o.1["dbDriver"].as_str(), o.1["tablesCount"].as_i64()), (200, Some(false), Some("sqlite"), Some(0)));
    for action in ["db/tables", "db/rows?table=teas", "migrations"] {
        let a = get(&s, action);
        assert!(a.0 == 500 && said(&a).contains("not a database"), "{action}: {}", a.1.to_json_string());
    }
    for (action, body) in [("db/query", r#"{"sql":"SELECT 1 FROM sqlite_master"}"#), ("migrations/run", ""), ("migrations/rollback", ""), ("ui/crud", r#"{"model":"tea","fields":"name"}"#)] {
        let a = post(&s, action, body);
        assert!(a.0 == 500 && said(&a).contains("not a database"), "{action}: {}", a.1.to_json_string());
    }
    let c = get(&s, "ui/catalog");
    assert_eq!((c.0, c.1["tables"].to_json_string().as_str()), (200, "[]"));
    // It is back: the next request finds it
    fs::remove_file(&file).unwrap();
    Connection::open_sqlite(&file.to_string_lossy(), true).unwrap().exec("CREATE TABLE teas (id INTEGER)").unwrap();
    let o = get(&s, "overview").1;
    assert_eq!((o["dbConnected"].as_bool(), o["tablesCount"].as_i64()), (Some(true), Some(1)));
    assert_eq!(post(&s, "db/query", r#"{"sql":"SELECT 1"}"#).0, 200);

    // The app's own, whose jobs are gone while it runs
    let mut s = studio(&dir, Env::default());
    let db = Connection::open_sqlite(&file.to_string_lossy(), true).unwrap();
    s.queue = Some(Queue::with_sqlite(db.clone()).unwrap());
    s.db = Some(db.clone());
    db.exec("DROP TABLE _lyn_jobs").unwrap();
    assert_eq!(get(&s, "overview").0, 200);
    for a in [get(&s, "queue"), post(&s, "queue/work", ""), post(&s, "queue/retry", r#"{"id":1}"#), post(&s, "queue/forget", r#"{"all":true}"#)] {
        assert!(a.0 == 500 && said(&a).contains("_lyn_jobs"), "{}", a.1.to_json_string());
    }
}

/// Reading makes nothing: no table of migrations, jobs or locks.
#[cfg(feature = "sqlite")]
#[test]
fn reading_changes_nothing() {
    let dir = folder("reads");
    fs::create_dir_all(dir.join("database/migrations")).unwrap();
    fs::write(dir.join("database/migrations/001_teas.sql"), "CREATE TABLE teas (id INTEGER);\n-- down\nDROP TABLE teas;\n").unwrap();
    let mut s = studio(&dir, Env::default());
    // (as the app opened it: without a log next to it)
    let db = Connection::open_sqlite(&dir.join("plain.sqlite").to_string_lossy(), false).unwrap();
    db.exec("CREATE TABLE cups (id INTEGER)").unwrap();
    let permissions = Permissions::new();
    (s.db, s.live, s.permissions) = (Some(db.clone()), Some(LiveHub::new()), Some(permissions));
    let tasks = crate::schedule::Scheduler::new();
    tasks.use_database(&db);
    tasks.hourly("t", || Ok(()));
    s.use_schedule(&tasks);
    let schema = || (db.query_json("SELECT * FROM sqlite_master", &[], 100, true).unwrap().0, db.scalar_string("PRAGMA journal_mode", &[]).unwrap());
    let before = schema();
    for action in ["overview", "routes", "graph", "services", "middlewares", "impersonation", "db/tables", "db/rows?table=cups", "migrations", "queue", "live", "schedules", "mail", "cache", "profiler", "ui/catalog", "diagnostics"] {
        assert_eq!(get(&s, action).0, 200, "{action}");
    }
    assert_eq!(post(&s, "db/query", r#"{"sql":"SELECT * FROM cups"}"#).0, 200);
    assert_eq!(schema(), before);
    let m = get(&s, "migrations").1;
    assert_eq!((m["migrations"][0]["status"].as_str(), m["migrations"][0]["batch"].is_null()), (Some("pending"), true));
    assert_eq!(post(&s, "migrations/run", "").1["applied"].to_json_string(), r#"["001_teas"]"#);
    assert_eq!(get(&s, "migrations").1["migrations"][0]["status"].as_str(), Some("ran"));
}

/// A long question of somebody in Studio doesn't hold up the app, which has one connection.
#[cfg(feature = "sqlite")]
#[test]
fn a_slow_query_of_studio_leaves_the_app_alone() {
    let dir = folder("slow");
    let mut s = studio(&dir, Env::default());
    let db = database(&dir, "CREATE TABLE teas (id INTEGER); INSERT INTO teas VALUES (1)");
    s.db = Some(db.clone());
    let slow = r#"{"sql":"WITH RECURSIVE n(i) AS (SELECT 1 UNION ALL SELECT i + 1 FROM n WHERE i < 3000000) SELECT COUNT(*) AS n FROM n"}"#;
    std::thread::scope(|t| {
        let asked = t.spawn(|| post(&s, "db/query", slow));
        let mut meanwhile = 0;
        while !asked.is_finished() {
            db.execute("UPDATE teas SET id = id + 1", &[]).unwrap();
            meanwhile += 1;
            std::thread::sleep(std::time::Duration::from_millis(2));
        }
        assert_eq!(asked.join().unwrap().1["rows"][0]["n"].as_i64(), Some(3_000_000));
        assert!(meanwhile > 3, "{meanwhile}");
    });
    assert!(post(&s, "db/query", r#"{"sql":"SELECT id FROM teas"}"#).1["rows"][0]["id"].as_i64().unwrap() > 3, "and it sees what the app wrote");
    // With another file attached, only the app's connection has all
    assert!(db.aside().is_some());
    db.exec("ATTACH ':memory:' AS more; CREATE TABLE more.cups (id INTEGER)").unwrap();
    assert!(db.aside().is_none() && Connection::open_memory().unwrap().aside().is_none());
    assert_eq!(post(&s, "db/query", r#"{"sql":"SELECT * FROM more.cups"}"#).0, 200);
}

/// No message shows a password: of a refusal as well as of a failure, and of what jobs say.
#[test]
fn messages_without_secrets() {
    let dir = folder("masks");
    let mut s = studio(&dir, env("DB_PASSWORD=s3cr3t-of-env\n"));
    let q = Queue::memory();
    q.register("fails", |job, _| {
        job.progress(10, "asking redis://app:S3cr/et@1@host", None);
        job.for_visitors("no answer from redis://app:S3cr/et@1@host");
        Err("password=s3cr3t-of-env; and pgsql://app:S3cr/et@1@host is down".into())
    });
    q.dispatch("fails", Json::Null, DispatchOptions { max_attempts: 1, ..Default::default() }).unwrap();
    q.work("default", 5);
    s.queue = Some(q);
    let j = get(&s, "queue").1;
    assert!(j["failed"][0]["error_message"].as_str().is_some_and(|e| e.starts_with("password=••••••••") && e.ends_with("pgsql://••••••••@host is down")), "{}", j.to_json_string());
    assert_eq!(j["progress"][0]["message"].as_str(), Some("The job failed"));
    assert!(j["progress"][0]["error"].as_str().is_some_and(|e| e.starts_with("password=••••••••")));
    for a in [post(&s, "ui/add", r#"{"name":"s3cr3t-of-env"}"#), post(&s, "impersonation/start", r#"{"email":"x:S3cr/et@1@host"}"#), get(&s, "ui/remote?repo=app:S3cr/et@1@host")] {
        assert!(a.0 >= 400 && said(&a).contains("••••••••") && !said(&a).contains("s3cr3t-of-env"), "{}", said(&a));
    }
    let all = j.to_json_string();
    assert!(!all.contains("S3cr") && !all.contains("s3cr3t") && !all.contains("et@1"), "{all}");
    let a = post(&s, "ui/add", &Json::from_pairs([("name", Json::from("é".repeat(3000)))]).to_json_string());
    assert_eq!(said(&a).chars().count(), 1001);
}
