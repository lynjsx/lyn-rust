//! The bundled example apps, each built and run as an app of one's own.

#![cfg_attr(not(feature = "sqlite"), allow(unused_imports))]

use std::path::Path;

use lyn::{cli, Json};

mod common;
use common::Server;

#[test]
fn site() {
    let s = Server::start("examples/site", &[]);
    s.has("/", &["<meta name=\"lyn-navigation\" content=\"spa\">", "/site.css", "<title>Tea shop</title>", "Tea, and things to make it in."]);
    s.has("/site.css", &[".site.dark"]);

    let found = s.has("/products?sort=price&q=tea", &["Green tea", "$3.90", "<title>Products matching tea</title>", "/products?sort=price&amp;q=tea"]);
    assert!(found.find("Black tea") < found.find("Green tea") && !found.contains("Mug"), "{found}");
    let by_name = s.has("/products", &["Teapot"]);
    assert!(by_name.find("Black tea") < by_name.find("Mug"));
    s.has("/products?q=coffee", &["No products match"]);

    let (status, head, _) = s.ask("GET", "/products/tea", &[], "");
    assert_eq!(status, 302);
    assert!(head.contains("Location: /products/green-tea"));
    s.has("/products/green-tea", &["<title>Green tea</title>", "Add to cart", "$4.50"]);
    let (status, body) = s.get("/products/nonexistent");
    assert_eq!(status, 404);
    assert!(body.contains("Nothing here") && body.contains("/products/nonexistent"), "{body}");

    s.has("/about", &["About us", "<meta name=\"description\" content=\"Who sells the tea\">"]);
    assert!(s.get("/api/health").1.contains("Tea shop"));
    assert!(s.get("/api/catalog").1.contains("\"price\":3400"));
}

#[cfg(feature = "sqlite")]
#[test]
fn taskboard() {
    let s = Server::start("examples/taskboard", &[]);
    let board = s.has("/", &["data-pe-comp=\"Board\"", "Compile .lynrs JSX to native Rust", "Recalc Velocity", "window.__lyn.register(\"Board\""]);
    assert!(!board.contains("permission=\""));
    let about = s.has("/about", &["About Rust TaskBoard"]);
    assert!(!about.contains("register("), "{about}");

    let all = s.call("create_task", r#"["Ship it","high"]"#);
    let id = all.as_array().unwrap().last().unwrap()["id"].as_i64().unwrap();
    s.has("/", &["Ship it"]);
    let moved = s.call("move_task", &format!(r#"[{id},"done"]"#));
    assert_eq!(moved.as_array().unwrap().last().unwrap()["col"].as_str(), Some("done"));
    for (f, args, status, says) in [
        ("create_task", r#"["  ","high"]"#.to_string(), 400, "needs a title"),
        ("create_task", r#"["x","asap"]"#.to_string(), 400, "No such priority"),
        ("move_task", format!(r#"[{id},"nowhere"]"#), 400, "No such column"),
        ("tasks", "[]".to_string(), 404, "Unknown server function"),
        ("tasks_csv_import", r#"["title\nx"]"#.to_string(), 404, "Unknown server function"),
    ] {
        let (got, body) = s.rpc(f, &args, &[]);
        assert!(got == status && body.contains(says), "{f}{args}: {got} {body}");
    }
    assert_eq!(s.call("delete_task", &format!("[{id}]")).as_array().unwrap().len(), 5);
    assert_eq!(s.call("compute_sprint_velocity", "[3]").as_i64(), Some(39));

    // Who isn't let in by the Admin Console is nobody here
    let stranger = &["Host: shop.example.com", "X-Forwarded-For: 203.0.113.9"];
    assert_eq!(s.rpc("delete_task", "[1]", stranger).0, 401);
    assert_eq!(s.ask("GET", "/", stranger, "").0, 401);

    let admin = &["X-Lyn-Admin: 1", "Content-Type: application/json"];
    let (status, _, schema) = s.ask("GET", "/_lyn/admin/api/schema", admin, "");
    assert!(status == 200 && schema.contains("tasks_csv_import"), "{schema}");
    let csv = r#"{"id":"admin_rpc:tasks_csv_import","args":{"csv":"title,priority,col\nImported,high,todo\n,high,todo\nBad,asap,todo\n"}}"#;
    let (status, _, body) = s.ask("POST", "/_lyn/admin/api/invoke", admin, csv);
    assert_eq!((status, Json::parse(&body).unwrap()["result"]["imported"].as_i64()), (200, Some(1)), "{body}");
    s.has("/", &["Imported"]);

    assert!(s.get("/_lyn/studio/api/overview").1.contains("\"id\":\"lyn-rust\""));
}

#[cfg(feature = "sqlite")]
#[test]
fn kanban() {
    let s = Server::start("examples/kanban", &[]);
    s.has("/", &["SprintFlow Core", "SFL-101", "/style.css", "<title>SFL Board — SprintFlow</title>", "data-col-id"]);
    s.has("/?project=API&q=redis", &["Realtime API &amp; Edge", "API-202"]);
    s.has("/sprints", &["Product Backlog", "Sprint 14"]);
    s.has("/team", &["Maya Lin", "Team Capacity"]);
    s.has("/insights", &["kanban:overdue_digest"]);
    s.has("/login", &["Sign In", "Or instant demo persona"]);
    s.has("/style.css", &[".kanban-board"]);
    assert_eq!(s.get("/nowhere").0, 404);
    s.has("/api/projects/metrics?project=SFL", &["\"total_tasks\":16"]);

    // A card is made, opened, moved above another, and the columns keep their order
    let id = s.call("quick_create_task", r#"[1,1,"From a test",0]"#)["id"].as_i64().unwrap();
    assert_eq!(s.call("get_task_detail", &format!("[{id}]"))["title"].as_str(), Some("From a test"));
    let first = |column: i64| {
        let board = s.call("load_kanban_board", r#"["SFL"]"#);
        board["tasks"].as_array().unwrap().iter().find(|t| t["column_id"].as_i64() == Some(column)).unwrap()["id"].as_i64().unwrap()
    };
    let moved = s.call("move_kanban_task", &format!("[{id},2,{}]", first(2)));
    assert_eq!((moved["column_name"].as_str(), moved["wip_exceeded"].as_bool()), (Some("Ready"), Some(false)));
    assert_eq!(first(2), id);
    assert_eq!(s.rpc("move_kanban_task", &format!("[{id},6,0]"), &[]).0, 400); // (another project's column)

    // A file of a task: sent, listed, read
    let form = "--b\r\nContent-Disposition: form-data; name=\"file\"; filename=\"a.txt\"\r\nContent-Type: text/plain\r\n\r\nhello\r\n--b--\r\n";
    let (status, _, body) = s.ask("POST", &format!("/api/tasks/{id}/attachments"), &["Content-Type: multipart/form-data; boundary=b", "X-Lyn-Rpc: 1"], form);
    assert_eq!(status, 201, "{body}");
    let file = Json::parse(&body).unwrap()["download_url"].as_str().unwrap().to_string();
    assert_eq!(s.get(&file), (200, "hello".into()));

    // A job is whose it is
    let job = s.call("dispatch_project_export", "[1]")["job_id"].as_i64().unwrap();
    let csv = format!("/api/exports/{job}/download");
    assert!(s.get(&csv).1.starts_with("Code,Title,Column"));
    s.has(&format!("/jobs/{job}"), &["Exported SFL CSV ("]);

    // Signing in: a wrong password, a right one, and what a member may not
    assert_eq!(s.rpc("sign_in_user", r#"["lucas@sprintflow.io","wrong"]"#, &[]).0, 401);
    let h = ["Content-Type: application/json", "X-Lyn-Rpc: 1"];
    let (status, head, _) = s.ask("POST", "/_lyn/rpc", &h, r#"{"fn":"sign_in_user","args":["lucas@sprintflow.io","demo1234"]}"#);
    assert_eq!(status, 200);
    let cookie = head.lines().find_map(|l| l.strip_prefix("Set-Cookie: ")).unwrap().split(';').next().unwrap();
    let lucas = &[&*format!("Cookie: {cookie}")];
    assert_eq!(s.rpc("delete_kanban_task", &format!("[{id}]"), lucas).0, 403);
    assert_eq!(s.rpc("create_sprint", r#"[1,"Mine","","",""]"#, lucas).0, 403);
    assert_eq!(s.ask("GET", &csv, lucas, "").0, 404);
    assert_eq!(s.ask("GET", &format!("/jobs/{job}"), lucas, "").0, 404);
    assert!(!s.ask("GET", "/", lucas, "").2.contains("Add Column"));
    // Nobody, or whoever writes a cookie themselves
    for cookie in ["sprintflow_session=nobody", "sprintflow_session=1", "sprintflow_session=eyJzdWIiOiIxIn0.x"] {
        let nobody = &[&*format!("Cookie: {cookie}")];
        let (status, head, _) = s.ask("GET", "/", nobody, "");
        assert!(status == 302 && head.contains("Location: /login"), "{head}");
        assert_eq!(s.rpc("load_kanban_board", r#"["SFL"]"#, nobody).0, 401);
        assert_eq!(s.ask("GET", &file, nobody, "").0, 401);
        assert_eq!(s.ask("GET", "/_lyn/live?channels=kanban_board&cursor=0", nobody, "").0, 403);
    }
    assert_eq!(s.ask("GET", "/_lyn/live?channels=kanban_board,job:1&cursor=0", lucas, "").0, 200);

    let admin = &["X-Lyn-Admin: 1", "Content-Type: application/json"];
    assert!(s.ask("GET", "/_lyn/admin/api/schema", admin, "").2.contains("Workspace Health"));
    let (_, _, body) = s.ask("POST", "/_lyn/admin/api/invoke", admin, r#"{"id":"admin_rpc:sf_import_users","args":{"csv":"name,email,role,title\nNew,new@sprintflow.io,member,QA"}}"#);
    assert_eq!(Json::parse(&body).unwrap()["result"]["imported"].as_i64(), Some(1), "{body}");

    // Studio's Account Impersonation: the app takes the visitor for the one who was picked
    let studio = &["X-Lyn-Studio: 1", "Content-Type: application/json"];
    assert!(s.get("/_lyn/studio/api/impersonation").1.contains(r#""id":"nadia@sprintflow.io""#));
    let (status, head, body) = s.ask("POST", "/_lyn/studio/api/impersonation/start", studio, r#"{"id":"lucas@sprintflow.io"}"#);
    assert_eq!(status, 200, "{body}");
    let lucas = format!("Cookie: {}", head.lines().find_map(|l| l.strip_prefix("Set-Cookie: ")).unwrap().split(';').next().unwrap());
    assert_eq!(s.rpc("create_sprint", r#"[1,"Mine","","",""]"#, &[&lucas]).0, 403);

    // In production nobody is signed in before they sign in, or becomes another; admins of the app are the Console's
    let s = Server::start("examples/kanban", &[("LYN_ENV", "production"), ("APP_SECRET", "0123456789abcdef0123456789abcdef")]);
    assert_eq!(s.get("/").0, 302);
    assert!(!s.has("/login", &["Sign In"]).contains("maya@sprintflow.io\\\""));
    assert_eq!(s.rpc("switch_user", "[1]", &[]).0, 403);
    for (who, status) in [("maya", 200), ("lucas", 403)] {
        let (_, head, _) = s.ask("POST", "/_lyn/rpc", &h, &format!(r#"{{"fn":"sign_in_user","args":["{who}@sprintflow.io","demo1234"]}}"#));
        let cookie = head.lines().find_map(|l| l.strip_prefix("Set-Cookie: ")).unwrap().split(';').next().unwrap();
        assert_eq!(s.ask("GET", "/_lyn/admin/api/schema", &["X-Lyn-Admin: 1", &format!("Cookie: {cookie}")], "").0, status, "{who}");
    }
}

#[cfg(feature = "sqlite")]
#[test]
fn roster() {
    let s = Server::start("examples/roster", &[]);
    let page = s.has("/", &["ShiftGrid", "Unassigned Shifts", "Daily Staffing Coverage", "/style.css", "Elena Vance"]);
    assert!(!page.contains("password_hash") && !page.contains("pbkdf2"), "{page}");
    s.has("/requests", &["Shift Swaps", "pending item(s)"]);
    s.has("/staff", &["Staff &amp; Departments", "Amara Okafor"]);
    s.has("/analytics", &["Department Budget Utilization"]);
    s.has("/login", &["Sign in to workspace"]);
    s.has("/style.css", &[".roster-table"]);
    assert_eq!(s.get("/nowhere").0, 404);
    s.has("/api/holidays?year=2026&country=US", &["2026"]);
    s.has("/api/roster/forecast", &["projected_cost"]);

    // On a day of approved time off no shift is theirs
    let week = s.call("list_week_roster", r#"[""]"#);
    let days: Vec<&str> = week["days"].as_array().unwrap().iter().map(|d| d["date"].as_str().unwrap()).collect();
    assert_eq!(days.len(), 7);
    let employees = week["employees"].as_array().unwrap();
    let (who, off) = employees.iter().find_map(|e| days.iter().find(|d| e["off"][**d].as_str().is_some()).map(|d| (e["id"].as_i64().unwrap(), *d))).expect("somebody's day off");
    let shift = |who: i64, date: &str| {
        format!(r#"[{{"id":0,"employee_id":{who},"department_id":1,"work_date":"{date}","start_time":"08:00","end_time":"16:00","break_mins":30,"shift_type":"morning","status":"draft","notes":"","dept_code":"","dept_color":"","hours":0}}]"#)
    };
    assert!(!s.call("preview_shift_conflicts", &shift(who, off))["hard"].as_array().unwrap().is_empty());
    let (status, body) = s.rpc("save_shift", &shift(who, off), &[]);
    assert!(status >= 400 && body.contains("PTO"), "{status} {body}");
    assert_eq!(s.rpc("save_shift", &shift(0, "someday"), &[]).0, 400);

    let job = s.call("dispatch_payroll_export", r#"[""]"#)["job_id"].as_i64().unwrap();
    let csv = format!("/api/payroll/{job}/download");
    assert!(s.get(&csv).1.starts_with("Employee,Department,Role,HourlyRate"));

    let h = ["Content-Type: application/json", "X-Lyn-Rpc: 1"];
    let (_, head, _) = s.ask("POST", "/_lyn/rpc", &h, r#"{"fn":"switch_persona","args":[4]}"#);
    let cookie = head.lines().find_map(|l| l.strip_prefix("Set-Cookie: ")).unwrap().split(';').next().unwrap();
    let staff = &[&*format!("Cookie: {cookie}")];
    assert_eq!(s.rpc("publish_week", r#"[""]"#, staff).0, 403);
    assert_eq!(s.ask("GET", &csv, staff, "").0, 404);
    assert_eq!(s.rpc("list_week_roster", r#"[""]"#, &["Cookie: shiftgrid_session=1"]).0, 401);

    assert!(s.ask("GET", "/_lyn/admin/api/schema", &["X-Lyn-Admin: 1"], "").2.contains("ShiftGrid"));
}

#[cfg(feature = "sqlite")]
#[test]
fn coop() {
    let s = Server::start("examples/coop", &[]);
    s.has("/", &["BayaniCoop", "Elena Santos", "Quick Role Switcher"]);
    s.has("/balances", &["Personal Statement of Account", "Cooperative Balance Sheet"]);
    s.has("/savings", &["Share Capital (CBU)", "Record Deposit"]);
    s.has("/loans", &["Live Amortization Quote", "Regular Multi-Purpose Loan"]);
    s.has("/appliances", &["Appliance Loan Configurator", "FrostFree Inverter Refrigerator"]);
    s.has("/store", &["Coop Mart Online Store", "Dinorado Premium Rice"]);
    s.has("/raffles", &["Annual General Assembly Grand Raffle 2026", "GA26-0001"]);
    s.has("/approvals", &["Lia Navarro", "LN-2026-0003"]);
    s.has("/employees", &["Configurable Loan Products", "Active Loan Configurations"]);
    s.has("/board", &["Board of Directors Roster", "RES-2026-02"]);
    s.has("/petty-cash", &["Petty Cash Vouchers (PCV)", "PCV-2026-013"]);
    s.has("/login", &["Quick Demo Accounts"]);
    s.has("/signup", &["New Member Signup"]);
    s.has("/style.css", &["--primary: #0f6b4a"]);
    s.has("/favicon.svg", &["<svg"]);
    assert_eq!(s.get("/nowhere").0, 404);

    s.has("/export/ledger.csv", &["CBU-2026"]);
    s.has("/api/v1/health", &["bayanicoop-api"]);
    s.has("/api/v1/summary", &["total_assets"]);
    s.has("/api/v1/loan-configs", &["Regular Multi-Purpose Loan"]);
    s.has("/api/v1/loan-quote?config_id=1&principal=20000&term_months=12", &["monthly_payment"]);
    s.has("/api/v1/store/products", &["APP-REF-230"]);
    s.has("/api/v1/raffles", &["GA26-0001"]);

    let before = s.call("load_savings", "[]")["member"]["regular_savings"].as_f64().unwrap();
    let after = s.call("savings_deposit", r#"[1,"regular_savings",2500,"a test"]"#);
    assert_eq!(after["member"]["regular_savings"].as_f64(), Some(before + 2500.0));
    let (status, body) = s.rpc("savings_deposit", r#"[1,"regular_savings",5,""]"#, &[]);
    assert!(status == 422 && body.contains("Minimum deposit"), "{body}");
    assert!(s.call("loans_quote", "[1,30000,12]")["quote"]["monthly_payment"].as_f64().unwrap() > 2500.0);
    assert!(s.call("submit_raffle_draw", "[1,0]")[0]["winner_ticket_no"].as_str().is_some());
    assert!(s.call("submit_member_decision", r#"[7,"approve"]"#)["pending_members"].as_array().unwrap().is_empty());

    // Whoever signs up waits: no page but /pending, no data, until somebody lets them in
    let h = ["Content-Type: application/json", "X-Lyn-Rpc: 1"];
    let (status, head, body) = s.ask("POST", "/_lyn/rpc", &h, r#"{"fn":"sign_up","args":["Juan Cruz","juan@coop.local","","","",5000,"secret9"]}"#);
    assert_eq!(status, 200, "{body}");
    let cookie = format!("Cookie: {}", head.lines().find_map(|l| l.strip_prefix("Set-Cookie: ")).unwrap().split(';').next().unwrap());
    let (status, head, _) = s.ask("GET", "/board", &[&cookie], "");
    assert!(status == 302 && head.contains("Location: /pending"), "{head}");
    assert!(s.ask("GET", "/pending", &[&cookie], "").2.contains("Juan Cruz"));
    assert_eq!(s.rpc("load_savings", "[]", &[&cookie]).0, 401);
    assert_eq!(s.rpc("sign_in", r#"["juan@coop.local","coop1234"]"#, &[]).0, 401);
    assert_eq!(s.rpc("load_savings", "[]", &["Cookie: bayanicoop_session=1"]).0, 401);

    let admin = &["X-Lyn-Admin: 1", "Content-Type: application/json"];
    let (status, _, body) = s.ask("POST", "/_lyn/admin/api/invoke", admin, r#"{"id":"coop_members","args":{}}"#);
    assert!(status == 200 && body.contains("Juan Cruz") && !body.contains("password"), "{body}");
}

/// The password of the coop's first members is in this repository. In production it opens nothing and nobody is offered it, but
/// with DEMO_LOGIN=on: for a public demo.
#[cfg(feature = "sqlite")]
#[test]
fn coop_has_no_sample_accounts_in_production() {
    let key = "APP_KEY=a-key-for-this-test-of-32-characters\n";
    let sample = r#"["elena@coop.local","coop1234"]"#;
    let start = |folder: &str, env: &str| {
        let (dir, exe) = common::app_in("examples/coop", folder, &format!("{key}LYN_ENV=production\n{env}"));
        // (that of the other test came along)
        for e in std::fs::read_dir(dir.join("database")).unwrap().flatten().filter(|e| e.path().is_file()) {
            std::fs::remove_file(e.path()).unwrap();
        }
        Server::start_in(&dir, exe, &[])
    };
    for (folder, env) in [("coop-production", ""), ("coop-production-off", "DEMO_LOGIN=off\n")] {
        let s = start(folder, env);
        let page = s.has("/login", &["Password", "Apply for Coop Membership"]);
        for word in ["coop1234", "Demo Accounts", "@coop.local", "Elena"] {
            assert!(!page.contains(word), "the sign-in page says {word}: {page}");
        }
        assert_eq!(s.rpc("sign_in", sample, &[]).0, 401);
        assert_eq!(s.rpc("switch_demo", r#"["elena@coop.local"]"#, &[]).0, 403);
    }

    let s = start("coop-public-demo", "DEMO_LOGIN=on\n");
    s.has("/login", &["Quick Demo Accounts", "coop1234", "Ramon Torres"]);
    assert_eq!(s.ask("GET", "/", &[], "").0, 302, "nobody is signed in at first");
    assert_eq!(s.rpc("sign_in", r#"["elena@coop.local","coop12345"]"#, &[]).0, 401);
    assert_eq!(s.rpc("sign_in", sample, &[]).0, 200);
    assert_eq!(s.rpc("switch_demo", r#"["marco@coop.local"]"#, &[]).0, 200);
    // Whoever signs up there has an account of their own, which only their password opens
    assert_eq!(s.rpc("sign_up", r#"["Juan Cruz","juan@coop.local","","","",5000,"secret9"]"#, &[]).0, 200);
    assert_eq!(s.rpc("switch_demo", r#"["juan@coop.local"]"#, &[]).0, 404);
}

/// A cached runtime script of another version breaks the page that links it: pages link it with its version, and only
/// that address is cached without asking.
#[test]
fn runtime_scripts_are_cached_only_at_their_version() {
    let s = Server::start("examples/site", &[]);
    let v = lyn::runtime::runtime_version();
    assert_eq!(v.len(), 16);
    let cache = |path: &str, headers: &[&str]| {
        let (status, head, _) = s.ask("GET", path, headers, "");
        let line = |name: &str| head.lines().find_map(|l| l.strip_prefix(name)).map(|v| v.trim().to_string());
        (status, line("Cache-Control:").unwrap_or_default(), line("ETag:").unwrap_or_default())
    };
    let page = s.has("/", &[&format!("<meta name=\"lyn-version\" content=\"{v}\">")]);
    for name in ["lyn.js", "nav.js"] {
        assert!(page.contains(&format!("src=\"/_lyn/{name}?v={v}\"")), "{name} is linked without its version");
        assert!(!page.contains(&format!("/_lyn/{name}\"")), "{name} is linked without its version");
        let (status, how, _) = cache(&format!("/_lyn/{name}?v={v}"), &[]);
        assert_eq!((status, how.as_str()), (200, "public, max-age=31536000, immutable"));
        for other in [format!("/_lyn/{name}?v=0123456789abcdef"), format!("/_lyn/{name}?v="), format!("/_lyn/{name}")] {
            let (status, how, _) = cache(&other, &[]);
            assert_eq!((status, how.as_str()), (200, "no-cache"), "{other}");
        }
    }
    // Asking again answers the same about caching
    let etag = cache("/_lyn/lyn.js", &[]).2;
    let (status, how, _) = cache("/_lyn/lyn.js", &[&format!("If-None-Match: {etag}")]);
    assert_eq!((status, how.as_str()), (304, "no-cache"));
}

#[test]
fn examples_have_no_problems() {
    for name in ["site", "taskboard", "kanban", "roster", "coop"] {
        let dir = Path::new(env!("CARGO_MANIFEST_DIR")).join("examples").join(name);
        let mut out = Vec::new();
        let code = cli::run(&["lynrs".into(), "check".into(), dir.to_string_lossy().into_owned()], &mut out);
        assert_eq!(code, 0, "{name}: {}", String::from_utf8_lossy(&out));
    }
}

/// `split:plan` finds the services the functions name.
#[test]
fn a_split_plan_has_the_services() {
    let dir = Path::new(env!("CARGO_MANIFEST_DIR")).join("examples/taskboard");
    let mut out = Vec::new();
    let args = ["lynrs", "split:plan", dir.to_str().unwrap(), "--replicas", "2", "--port", "8080"].map(String::from);
    assert_eq!(cli::run(&args, &mut out), 0);
    let plan = String::from_utf8(out).unwrap();
    assert!(plan.contains("analytics=http://127.0.0.1:8081,http://127.0.0.1:8082"), "{plan}");
}
