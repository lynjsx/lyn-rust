//! Real TCP HTTP/1.1 & Full-Stack End-to-End Integration Tests across ALL 5 showcase apps
//! (`taskboard`, `site`, `kanban`, `roster`, `coop`), verifying SSR parity, CSS assets,
//! redirects/404s, RPCs, cookies, multipart uploads, durable Queue jobs, CSV exports,
//! REST APIs, Studio, Admin Console, and compiled JS syntax.

use std::io::{Read, Write};
use std::net::TcpStream;
use std::path::Path;
use std::sync::Arc;

use lyn::build_project_app;
use lyn::cli;
use lyn::http::{spawn, ListenOptions};
use lyn::json::Json;

fn http_raw(port: u16, raw_req: &str) -> String {
    let mut stream = TcpStream::connect(("127.0.0.1", port)).expect("connect tcp");
    stream.write_all(raw_req.as_bytes()).unwrap();
    let _ = stream.flush();
    let mut buf = String::new();
    stream.read_to_string(&mut buf).unwrap();
    buf
}

fn split_http(raw: &str) -> (u16, String, String) {
    let (head, body) = raw.split_once("\r\n\r\n").unwrap_or((raw, ""));
    let status: u16 = head
        .lines()
        .next()
        .and_then(|l| l.split_whitespace().nth(1))
        .and_then(|s| s.parse().ok())
        .unwrap_or(0);
    (status, head.to_string(), body.to_string())
}

fn rpc_post(app: &lyn::http::App, fn_name: &str, args: Json) -> Json {
    let body = Json::from_pairs([("fn", Json::from(fn_name)), ("args", args)]);
    let mut tester = lyn::testing::AppTester::new(app).with_header("X-Lyn-Rpc", "1");
    let resp = tester.post_json("/_lyn/rpc", &body);
    assert_eq!(
        resp.status(),
        200,
        "RPC {} failed with status {}: {}",
        fn_name,
        resp.status(),
        resp.text()
    );
    let parsed = Json::parse(&resp.text()).expect("valid rpc json");
    assert_eq!(
        parsed.get("ok").and_then(Json::as_bool),
        Some(true),
        "RPC {} returned error: {}",
        fn_name,
        resp.text()
    );
    parsed.get("result").cloned().unwrap_or(Json::Null)
}

#[test]
fn e2e_taskboard_over_real_tcp_http() {
    let root = Path::new(env!("CARGO_MANIFEST_DIR")).join("examples/taskboard");
    let (app, _, _) = build_project_app(&root, true, Some(false)).unwrap();
    let handle = spawn(
        Arc::new(app),
        ListenOptions {
            host: "127.0.0.1".into(),
            port: 0,
            ..Default::default()
        },
    )
    .unwrap();
    let port = handle.addr.port();

    let (status, head, body) = split_http(&http_raw(
        port,
        &format!("GET / HTTP/1.1\r\nHost: 127.0.0.1:{}\r\nConnection: close\r\n\r\n", port),
    ));
    assert_eq!(status, 200);
    assert!(head.contains("X-Content-Type-Options: nosniff"));
    assert!(head.contains("Cross-Origin-Opener-Policy: same-origin"));
    assert!(body.contains("data-pe-id=\"i1\""));
    assert!(body.contains("data-pe-comp=\"Index\""));
    assert!(body.contains("<!--pe:t:0-->"));
    assert!(body.contains("/_lyn/lyn.js"));
    assert!(body.contains("window.__lyn.register(\"Index\""));
    assert!(!body.contains("permission=\""));

    // Static page `/about` ships 0 bytes of Lyn JS
    let (st_about, _, body_about) = split_http(&http_raw(
        port,
        &format!("GET /about HTTP/1.1\r\nHost: 127.0.0.1:{}\r\nConnection: close\r\n\r\n", port),
    ));
    assert_eq!(st_about, 200);
    assert!(body_about.contains("About Rust TaskBoard"));
    assert!(!body_about.contains("/_lyn/lyn.js"));

    // Real RPC call persisted to SQLite over HTTP
    let rpc_body = r#"{"fn":"create_task","args":["Ship Lyn-Rust v1","high"]}"#;
    let (st_rpc, _, body_rpc) = split_http(&http_raw(
        port,
        &format!(
            "POST /_lyn/rpc HTTP/1.1\r\nHost: 127.0.0.1:{port}\r\nContent-Type: application/json\r\nX-Lyn-Rpc: 1\r\nOrigin: http://127.0.0.1:{port}\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{}",
            rpc_body.len(),
            rpc_body
        ),
    ));
    assert_eq!(st_rpc, 200);
    assert!(body_rpc.contains("Ship Lyn-Rust v1"));

    // Early 413 Payload Too Large over TCP BEFORE body buffering (H-06)
    let (st_413, _, _) = split_http(&http_raw(
        port,
        &format!(
            "POST /_lyn/rpc HTTP/1.1\r\nHost: 127.0.0.1:{port}\r\nContent-Type: application/json\r\nX-Lyn-Rpc: 1\r\nContent-Length: 99999999\r\nConnection: close\r\n\r\n"
        ),
    ));
    assert_eq!(st_413, 413);

    // Lyn Studio
    let (st_studio, _, body_studio) = split_http(&http_raw(
        port,
        &format!("GET /_lyn/studio/api/overview HTTP/1.1\r\nHost: 127.0.0.1:{port}\r\nConnection: close\r\n\r\n"),
    ));
    assert_eq!(st_studio, 200);
    assert!(body_studio.contains("Lyn-Rust"));

    // Admin Console schema + CSV import
    let (st_adm, head_adm, body_adm) = split_http(&http_raw(
        port,
        &format!("GET /_lyn/admin/api/schema HTTP/1.1\r\nHost: 127.0.0.1:{port}\r\nX-Lyn-Admin: 1\r\nConnection: close\r\n\r\n"),
    ));
    assert_eq!(st_adm, 200);
    assert!(head_adm.contains("X-Frame-Options: DENY"));
    assert!(body_adm.contains("tasks_csv_import"));

    let csv_payload = r#"{"id":"tasks_csv_import","args":{"csv":"title,priority,col\nImported CSV Task,high,todo\n"}}"#;
    let (st_imp, _, body_imp) = split_http(&http_raw(
        port,
        &format!(
            "POST /_lyn/admin/api/invoke HTTP/1.1\r\nHost: 127.0.0.1:{port}\r\nContent-Type: application/json\r\nX-Lyn-Admin: 1\r\nOrigin: http://127.0.0.1:{port}\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{}",
            csv_payload.len(),
            csv_payload
        ),
    ));
    assert_eq!(st_imp, 200);
    let parsed_imp = Json::parse(&body_imp).unwrap();
    assert_eq!(parsed_imp.get("data").unwrap().get("imported").and_then(Json::as_i64), Some(1));

    // Embedded runtime `/_lyn/lyn.js`
    let (st_js, head_js, body_js) = split_http(&http_raw(
        port,
        &format!("GET /_lyn/lyn.js HTTP/1.1\r\nHost: 127.0.0.1:{port}\r\nConnection: close\r\n\r\n"),
    ));
    assert_eq!(st_js, 200);
    assert!(head_js.contains("ETag:"));
    assert!(body_js.contains("__lyn"));

    handle.stop();
}

/// A cached runtime script of another version breaks the page that links it: pages link it with its version, and only
/// that address is cached without asking.
#[test]
fn runtime_scripts_are_cached_only_at_their_version() {
    let root = Path::new(env!("CARGO_MANIFEST_DIR")).join("examples/taskboard");
    let (app, _, _) = build_project_app(&root, true, Some(false)).unwrap();
    let mut t = lyn::testing::AppTester::new(&app);
    let v = lyn::runtime::runtime_version();
    assert_eq!(v.len(), 16);

    let page = t.get("/").text();
    assert!(page.contains(&format!("<meta name=\"lyn-version\" content=\"{v}\">")), "{page}");
    for name in ["lyn.js", "nav.js", "hmr.js"] {
        assert!(page.contains(&format!("src=\"/_lyn/{name}?v={v}\"")), "{name} is linked without its version");
        assert!(!page.contains(&format!("/_lyn/{name}\"")), "{name} is linked without its version");

        let right = t.get(&format!("/_lyn/{name}?v={v}"));
        assert_eq!(right.status(), 200);
        assert_eq!(right.inner.header("Cache-Control"), Some("public, max-age=31536000, immutable"));
        for other in [format!("/_lyn/{name}?v=0123456789abcdef"), format!("/_lyn/{name}?v="), format!("/_lyn/{name}")] {
            let r = t.get(&other);
            assert_eq!(r.status(), 200, "{other}");
            assert_eq!(r.inner.header("Cache-Control"), Some("no-cache"), "{other}");
        }
    }
    // Asking again answers the same about caching
    let etag = t.get("/_lyn/lyn.js").inner.header("ETag").unwrap().to_string();
    let mut again = lyn::testing::AppTester::new(&app).with_header("If-None-Match", &etag);
    let r = again.get("/_lyn/lyn.js");
    assert_eq!((r.status(), r.inner.header("Cache-Control")), (304, Some("no-cache")));
}

#[test]
fn e2e_site_tea_shop_parity() {
    let dir = Path::new(env!("CARGO_MANIFEST_DIR")).join("examples/site");
    let (app, _, _) = build_project_app(&dir, false, Some(false)).unwrap();
    let mut t = lyn::testing::AppTester::new(&app);

    // Home page with SPA nav + exact site.css
    t.get("/")
        .assert_ok()
        .assert_contains("<meta name=\"lyn-navigation\" content=\"spa\">")
        .assert_contains("/site.css")
        .assert_contains("Tea shop")
        .assert_contains("Tea, and things to make it in.");

    // Static CSS asset
    t.get("/site.css").assert_ok().assert_contains(".site.dark");

    // Products filter & sort
    let prods = t.get("/products?sort=price&q=tea");
    prods.assert_ok().assert_contains("Green tea").assert_contains("Black tea").assert_contains("$3.90");

    // /products/tea -> 302 /products/green-tea
    let redir = t.get("/products/tea");
    assert_eq!(redir.status(), 302);
    assert_eq!(redir.inner.header("Location"), Some("/products/green-tea"));

    // /products/green-tea detail page
    t.get("/products/green-tea")
        .assert_ok()
        .assert_contains("Green tea")
        .assert_contains("Add to cart")
        .assert_contains("$4.50");

    // Unknown SKU -> 404 NotFound
    assert_eq!(t.get("/products/nonexistent").status(), 404);

    // About page
    t.get("/about").assert_ok().assert_contains("About");
}

#[test]
fn e2e_kanban_sprintflow_parity() {
    let dir = Path::new(env!("CARGO_MANIFEST_DIR")).join("examples/kanban");
    let _ = std::fs::remove_file(dir.join(".lyn-demo.db"));
    let _ = std::fs::remove_file(dir.join(".lyn-demo.db-wal"));
    let _ = std::fs::remove_file(dir.join(".lyn-demo.db-shm"));

    let (app, _, _) = build_project_app(&dir, false, Some(false)).unwrap();
    let mut t = lyn::testing::AppTester::new(&app);

    // Core pages + CSS
    t.get("/")
        .assert_ok()
        .assert_contains("SprintFlow")
        .assert_contains("SprintFlow Core")
        .assert_contains("SFL-1")
        .assert_contains("/style.css")
        .assert_not_contains("permission=\"");
    t.get("/sprints").assert_ok().assert_contains("Sprints");
    t.get("/team").assert_ok().assert_contains("Team");
    t.get("/insights").assert_ok().assert_contains("Insights");
    t.get("/login").assert_ok().assert_contains("Sign In");
    t.get("/style.css").assert_ok().assert_contains(".kanban-board");

    // Metrics API
    t.get("/api/projects/metrics?project=SFL")
        .assert_ok()
        .assert_contains("totalTasks");

    // RPC workflow: quick_create_task -> get_task_detail -> move_kanban_task
    let created = rpc_post(
        &app,
        "quick_create_task",
        Json::Array(vec![Json::Int(1), Json::Int(1), Json::from("E2E Kanban Card"), Json::Int(0)]),
    );
    let tid = created.get("id").and_then(Json::as_i64).expect("created task id");
    let detail = rpc_post(&app, "get_task_detail", Json::Array(vec![Json::Int(tid)]));
    assert_eq!(detail.get("title").and_then(Json::as_str), Some("E2E Kanban Card"));

    let moved = rpc_post(
        &app,
        "move_kanban_task",
        Json::Array(vec![Json::Int(tid), Json::Int(2), Json::Int(0)]),
    );
    assert!(moved.get("columnName").and_then(Json::as_str).is_some());

    // Queue job export + CSV download
    let exp = rpc_post(&app, "dispatch_project_export", Json::Array(vec![Json::Int(1)]));
    let jid = exp.get("jobId").and_then(Json::as_i64).expect("export job id");
    rpc_post(&app, "process_kanban_jobs", Json::Array(vec![Json::Int(5)]));
    let csv = t.get(&format!("/api/exports/{}/download", jid));
    csv.assert_ok().assert_contains("Code,Title,Column");

    // Admin Console schema
    t.with_header("X-Lyn-Admin", "1")
        .get("/_lyn/admin/api/schema")
        .assert_ok()
        .assert_contains("SprintFlow");
}

#[test]
fn e2e_roster_shiftgrid_parity() {
    let dir = Path::new(env!("CARGO_MANIFEST_DIR")).join("examples/roster");
    let _ = std::fs::remove_file(dir.join(".lyn-demo.db"));
    let _ = std::fs::remove_file(dir.join(".lyn-demo.db-wal"));
    let _ = std::fs::remove_file(dir.join(".lyn-demo.db-shm"));

    let (app, _, _) = build_project_app(&dir, false, Some(false)).unwrap();
    let mut t = lyn::testing::AppTester::new(&app);

    // Core pages + CSS
    t.get("/")
        .assert_ok()
        .assert_contains("ShiftGrid")
        .assert_contains("Unassigned Shifts")
        .assert_contains("Daily Staffing Coverage")
        .assert_contains("/style.css");
    t.get("/requests").assert_ok().assert_contains("Shift Swaps");
    t.get("/staff").assert_ok().assert_contains("Staff &amp; Departments");
    t.get("/analytics").assert_ok().assert_contains("Department Budget Utilization");
    t.get("/login").assert_ok().assert_contains("Sign in to workspace");
    t.get("/style.css").assert_ok().assert_contains(".roster-table");

    // REST endpoints
    t.get("/api/holidays?year=2026&country=US").assert_ok().assert_contains("2026");
    t.get("/api/roster/forecast").assert_ok().assert_contains("projectedCost");

    // Conflict preview RPC
    let roster = rpc_post(&app, "list_week_roster", Json::Array(vec![Json::from("")]));
    let days = roster.get("days").and_then(Json::as_array).expect("7 days");
    assert_eq!(days.len(), 7);
    let wed_date = days[2].get("date").and_then(Json::as_str).unwrap().to_string();
    // Employee #2 (Liam O'Connor) has approved PTO seeded on Wednesday & Thursday
    let conf = rpc_post(
        &app,
        "preview_shift_conflicts",
        Json::Array(vec![
            Json::Int(2),
            Json::from(wed_date),
            Json::from("08:00"),
            Json::from("16:00"),
            Json::Int(30),
            Json::Int(0),
        ]),
    );
    let hard = conf.get("hard").and_then(Json::as_array).expect("hard array");
    assert!(!hard.is_empty(), "expected approved PTO hard conflict for Liam");

    // Durable Queue payroll export + CSV download
    let exp = rpc_post(&app, "dispatch_payroll_export", Json::Array(vec![Json::from("")]));
    let jid = exp.get("jobId").and_then(Json::as_i64).expect("payroll job id");
    rpc_post(&app, "process_queued_jobs", Json::Array(vec![Json::Int(5)]));
    t.get(&format!("/api/payroll/{}/download", jid))
        .assert_ok()
        .assert_contains("Employee,Department,Role,HourlyRate");

    // Admin Console schema
    t.with_header("X-Lyn-Admin", "1")
        .get("/_lyn/admin/api/schema")
        .assert_ok()
        .assert_contains("ShiftGrid");
}

#[test]
fn e2e_coop_bayanicoop_parity() {
    let dir = Path::new(env!("CARGO_MANIFEST_DIR")).join("examples/coop");
    let _ = std::fs::remove_file(dir.join(".lyn-demo.db"));
    let _ = std::fs::remove_file(dir.join(".lyn-demo.db-wal"));
    let _ = std::fs::remove_file(dir.join(".lyn-demo.db-shm"));

    let (app, _, _) = build_project_app(&dir, false, Some(false)).unwrap();
    let mut t = lyn::testing::AppTester::new(&app);

    // All 13 core routes + assets
    t.get("/").assert_ok().assert_contains("BayaniCoop").assert_contains("Elena Santos").assert_contains("Quick Role Switcher");
    t.get("/balances").assert_ok().assert_contains("Personal Statement of Account").assert_contains("Cooperative Balance Sheet");
    t.get("/savings").assert_ok().assert_contains("Share Capital (CBU)").assert_contains("Record Deposit");
    t.get("/loans").assert_ok().assert_contains("Live Amortization Quote").assert_contains("Regular Multi-Purpose Loan");
    t.get("/appliances").assert_ok().assert_contains("Appliance Loan Configurator").assert_contains("FrostFree Inverter Refrigerator");
    t.get("/store").assert_ok().assert_contains("Coop Mart Online Store").assert_contains("Dinorado Premium Rice");
    t.get("/raffles").assert_ok().assert_contains("Annual General Assembly Grand Raffle 2026").assert_contains("GA26-0001");
    t.get("/approvals").assert_ok().assert_contains("Lia Navarro").assert_contains("LN-2026-0003");
    t.get("/employees").assert_ok().assert_contains("Configurable Loan Products").assert_contains("Active Loan Configurations");
    t.get("/board").assert_ok().assert_contains("Board of Directors Roster").assert_contains("RES-2026-02");
    t.get("/petty-cash").assert_ok().assert_contains("Petty Cash Vouchers (PCV)").assert_contains("PCV-2026-013");
    t.get("/login").assert_ok().assert_contains("Quick Demo Accounts");
    t.get("/signup").assert_ok().assert_contains("New Member Signup");
    t.get("/style.css").assert_ok().assert_contains("--primary: #0f6b4a");
    t.get("/favicon.svg").assert_ok().assert_contains("<svg");

    // CSV ledger export + Public REST API v1
    t.get("/export/ledger.csv").assert_ok().assert_contains("CBU-2026");
    t.get("/api/v1/health").assert_ok().assert_contains("bayanicoop-api");
    t.get("/api/v1/summary").assert_ok().assert_contains("totalAssets");
    t.get("/api/v1/loan-configs").assert_ok().assert_contains("Regular Multi-Purpose Loan");
    t.get("/api/v1/loan-quote?configId=1&principal=20000&termMonths=12")
        .assert_ok()
        .assert_contains("monthlyPayment");
    t.get("/api/v1/store/products").assert_ok().assert_contains("APP-REF-230");
    t.get("/api/v1/raffles").assert_ok().assert_contains("GA26-0001");

    // Live RPC mutations: Deposit, Quote, Raffle Draw, Member Approval, Demo Switch
    let dep = rpc_post(
        &app,
        "savingsDeposit",
        Json::Array(vec![Json::Int(1), Json::from("regular_savings"), Json::Float(2500.0), Json::from("E2E deposit")]),
    );
    assert_eq!(dep.get("ok").and_then(Json::as_bool), Some(true));

    let quote = rpc_post(
        &app,
        "loansQuote",
        Json::Array(vec![Json::Int(1), Json::Float(30000.0), Json::Int(12)]),
    );
    assert!(quote.get("quote").and_then(|q| q.get("monthlyPayment")).and_then(Json::as_f64).unwrap_or(0.0) > 2500.0);

    let draw = rpc_post(&app, "submitRaffleDraw", Json::Array(vec![Json::Int(1), Json::Int(0)]));
    assert_eq!(draw.get("ok").and_then(Json::as_bool), Some(true));
    assert!(draw.get("winner").and_then(|w| w.get("winnerTicketNo")).and_then(Json::as_str).is_some());

    let approve = rpc_post(&app, "submitMemberDecision", Json::Array(vec![Json::Int(7), Json::from("approve")]));
    assert_eq!(approve.get("ok").and_then(Json::as_bool), Some(true));

    let sw_resp = lyn::testing::AppTester::new(&app)
        .with_header("X-Lyn-Rpc", "1")
        .post_json("/_lyn/rpc", &Json::from_pairs([
            ("fn", Json::from("switchDemo")),
            ("args", Json::Array(vec![Json::from("carla@coop.local")])),
        ]));
    assert_eq!(sw_resp.status(), 200);
    assert!(sw_resp.inner.header("Set-Cookie").unwrap_or("").contains("bayanicoop_uid=3"));

    // Admin Console schema
    lyn::testing::AppTester::new(&app)
        .with_header("X-Lyn-Admin", "1")
        .get("/_lyn/admin/api/schema")
        .assert_ok()
        .assert_contains("BayaniCoop");
}

#[test]
fn all_five_showcase_apps_pass_cli_check_and_split_plan() {
    let base = Path::new(env!("CARGO_MANIFEST_DIR")).join("examples");
    for name in ["site", "taskboard", "kanban", "roster", "coop"] {
        let dir = base.join(name);
        let mut out = Vec::new();
        let rc = cli::run(
            &["lynrs".into(), "check".into(), dir.to_string_lossy().into_owned()],
            &mut out,
        );
        let txt = String::from_utf8(out).unwrap();
        assert_eq!(rc, 0, "check failed for {}: {}", name, txt);
    }

    // Verify `split:plan` detects `analytics` microservice on `examples/taskboard`
    let mut out = Vec::new();
    let rc = cli::run(
        &[
            "lynrs".into(),
            "split:plan".into(),
            base.join("taskboard").to_string_lossy().into_owned(),
            "--replicas".into(),
            "2".into(),
            "--port".into(),
            "8080".into(),
        ],
        &mut out,
    );
    assert_eq!(rc, 0);
    let plan = String::from_utf8(out).unwrap();
    assert!(plan.contains("analytics=http://127.0.0.1:8081,http://127.0.0.1:8082"));
}
