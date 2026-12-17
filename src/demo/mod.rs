//! Thread-safe SQLite-backed backend runtime for ALL Lyn-Rust showcase apps
//! (`site`, `kanban`, `roster`, `coop`, `taskboard`) plus `lynrs new` starter RPCs.
//! Powers live RPCs, REST endpoints, multipart uploads, Queue jobs, Cron schedules,
//! Mailer digests, Live channels, Admin Console panels (including RFC-4180 CSV Import),
//! Granular RBAC roles/groups, and live SSR hydration from SQLite!

pub mod coop;
pub mod kanban;
pub mod roster;
pub mod site;

use std::collections::BTreeMap;
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex};
use std::time::{SystemTime, UNIX_EPOCH};

use crate::admin::{parse_csv_rfc4180, AdminGroupMeta, AdminItem, AdminPanel};
use crate::auth::Permissions;
use crate::compiler::AdminPanelType;
use crate::db::{row_to_json, Connection, SqlValue};
use crate::http::{App, Request, Response, RpcError};
use crate::json::Json;
use crate::live::LiveHub;
use crate::queue::Queue;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum DemoAppKind {
    Site,
    Kanban,
    Roster,
    Coop,
    Taskboard,
    Generic,
}

impl DemoAppKind {
    pub fn detect(project_dir: &Path) -> Self {
        let name = project_dir
            .file_name()
            .and_then(|s| s.to_str())
            .unwrap_or("")
            .to_ascii_lowercase();
        match name.as_str() {
            "site" => DemoAppKind::Site,
            "kanban" => DemoAppKind::Kanban,
            "roster" => DemoAppKind::Roster,
            "coop" => DemoAppKind::Coop,
            "taskboard" => DemoAppKind::Taskboard,
            _ => {
                // Fallback: inspect public/ or pages/
                if project_dir.join("public/site.css").is_file() {
                    DemoAppKind::Site
                } else if project_dir.join("ui/pages/sprints.lynrs").is_file() {
                    DemoAppKind::Kanban
                } else if project_dir.join("ui/pages/analytics.lynrs").is_file() {
                    DemoAppKind::Roster
                } else if project_dir.join("ui/pages/petty_cash.lynrs").is_file() {
                    DemoAppKind::Coop
                } else {
                    DemoAppKind::Generic
                }
            }
        }
    }
}

#[derive(Debug, Clone, Default)]
pub struct PageSsrData {
    pub title: String,
    pub extra_head: String,
    pub layout_state: BTreeMap<String, Json>,
    pub layout_props: BTreeMap<String, Json>,
    pub layout_live: Option<Json>,
    pub page_state: BTreeMap<String, Json>,
    pub page_props: BTreeMap<String, Json>,
    pub page_live: Option<Json>,
    pub user_id: Option<String>,
}

pub enum PageSsrDecision {
    Render(PageSsrData),
    Response(Response),
    NotFound,
}

// -----------------------------------------------------------------------------
// Zero-dependency Civil Calendar & Time Utilities (Howard Hinnant algorithm)
// -----------------------------------------------------------------------------

pub fn now_ts() -> i64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_secs() as i64)
        .unwrap_or(1_760_000_000)
}

/// Converts Unix day number (days since 1970-01-01) to `(year, month 1..12, day 1..31)`.
pub fn civil_from_days(z: i64) -> (i32, u32, u32) {
    let z = z + 719_468;
    let era = if z >= 0 { z } else { z - 146_096 } / 146_097;
    let doe = (z - era * 146_097) as u64; // [0, 146096]
    let yoe = (doe - doe / 1460 + doe / 36524 - doe / 146_096) / 365;
    let y = (yoe as i64) + era * 400;
    let doy = doe - (365 * yoe + yoe / 4 - yoe / 100);
    let mp = (5 * doy + 2) / 153;
    let d = doy - (153 * mp + 2) / 5 + 1;
    let m = if mp < 10 { mp + 3 } else { mp - 9 };
    let yr = if m <= 2 { y + 1 } else { y };
    (yr as i32, m as u32, d as u32)
}

/// Converts `(year, month 1..12, day 1..31)` to Unix day number.
pub fn days_from_civil(y: i32, m: u32, d: u32) -> i64 {
    let y = y as i64 - if m <= 2 { 1 } else { 0 };
    let era = if y >= 0 { y } else { y - 399 } / 400;
    let yoe = (y - era * 400) as u64;
    let m = m as u64;
    let d = d as u64;
    let doy = (153 * (if m > 2 { m - 3 } else { m + 9 }) + 2) / 5 + d - 1;
    let doe = yoe * 365 + yoe / 4 - yoe / 100 + doy;
    era * 146_097 + (doe as i64) - 719_468
}

pub fn today_days() -> i64 {
    now_ts().div_euclid(86_400)
}

pub fn format_days_ymd(days: i64) -> String {
    let (y, m, d) = civil_from_days(days);
    format!("{:04}-{:02}-{:02}", y, m, d)
}

pub fn parse_ymd_days(ymd: &str) -> Option<i64> {
    let mut parts = ymd.trim().split('-');
    let y: i32 = parts.next()?.parse().ok()?;
    let m: u32 = parts.next()?.parse().ok()?;
    let d: u32 = parts.next()?.parse().ok()?;
    if !(1..=12).contains(&m) || !(1..=31).contains(&d) {
        return None;
    }
    Some(days_from_civil(y, m, d))
}

pub fn today_ymd() -> String {
    format_days_ymd(today_days())
}

pub fn add_days_ymd(ymd: &str, delta: i64) -> String {
    let base = parse_ymd_days(ymd).unwrap_or_else(today_days);
    format_days_ymd(base + delta)
}

/// Day of week: 0 = Monday .. 6 = Sunday.
pub fn weekday_mon0(days: i64) -> usize {
    // 1970-01-01 was Thursday (index 3 when Mon=0)
    (days + 3).rem_euclid(7) as usize
}

pub fn monday_of_ymd(ymd: Option<&str>) -> String {
    let d = ymd.and_then(parse_ymd_days).unwrap_or_else(today_days);
    let dow = weekday_mon0(d) as i64;
    format_days_ymd(d - dow)
}

pub fn month_short(m: u32) -> &'static str {
    match m {
        1 => "Jan",
        2 => "Feb",
        3 => "Mar",
        4 => "Apr",
        5 => "May",
        6 => "Jun",
        7 => "Jul",
        8 => "Aug",
        9 => "Sep",
        10 => "Oct",
        11 => "Nov",
        12 => "Dec",
        _ => "Jan",
    }
}

pub fn dow_short(mon0: usize) -> &'static str {
    match mon0 {
        0 => "Mon",
        1 => "Tue",
        2 => "Wed",
        3 => "Thu",
        4 => "Fri",
        5 => "Sat",
        _ => "Sun",
    }
}

pub fn format_week_label(monday_ymd: &str) -> String {
    let d0 = parse_ymd_days(monday_ymd).unwrap_or_else(today_days);
    let d6 = d0 + 6;
    let (y0, m0, day0) = civil_from_days(d0);
    let (y6, m6, day6) = civil_from_days(d6);
    if m0 == m6 && y0 == y6 {
        format!("{} {} – {}, {}", month_short(m0), day0, day6, y0)
    } else {
        format!("{} {} – {} {}, {}", month_short(m0), day0, month_short(m6), day6, y6)
    }
}

pub fn format_ts_short(ts: i64) -> String {
    let days = ts.div_euclid(86_400);
    let secs = ts.rem_euclid(86_400);
    let (_, m, d) = civil_from_days(days);
    let hh = secs / 3600;
    let mm = (secs % 3600) / 60;
    format!("{} {:02}, {:02}:{:02}", month_short(m), d, hh, mm)
}

pub fn format_ts_iso(ts: i64) -> String {
    let days = ts.div_euclid(86_400);
    let secs = ts.rem_euclid(86_400);
    let (y, m, d) = civil_from_days(days);
    let hh = secs / 3600;
    let mm = (secs % 3600) / 60;
    let ss = secs % 60;
    format!("{:04}-{:02}-{:02}T{:02}:{:02}:{:02}Z", y, m, d, hh, mm, ss)
}

#[derive(Clone)]
pub struct DemoRuntime {
    pub kind: DemoAppKind,
    pub project_dir: PathBuf,
    pub db: Option<Connection>,
    pub kanban: Option<kanban::KanbanEngine>,
    pub roster: Option<roster::RosterEngine>,
    pub coop: Option<coop::CoopEngine>,
    fallback: Arc<Mutex<FallbackCounters>>,
}

#[allow(dead_code)]
#[derive(Default)]
struct FallbackCounters {
    cart: i64,
    tasks_open: i64,
    tasks_done: i64,
    shifts_open: i64,
    shifts_assigned: i64,
    roster_pending: i64,
    coop_savings: i64,
    coop_pending: i64,
}

impl DemoRuntime {
    pub fn open(db_path: &str) -> Self {
        let db = Connection::open_sqlite(db_path, true).ok();
        let rt = Self {
            kind: DemoAppKind::Generic,
            project_dir: PathBuf::from("."),
            db,
            kanban: None,
            roster: None,
            coop: None,
            fallback: Arc::new(Mutex::new(FallbackCounters {
                cart: 0,
                tasks_open: 4,
                tasks_done: 2,
                shifts_open: 3,
                shifts_assigned: 18,
                roster_pending: 2,
                coop_savings: 28500,
                coop_pending: 2,
            })),
        };
        rt.migrate_and_seed_legacy();
        rt
    }

    pub fn open_for_project(project_dir: &Path, live: LiveHub, queue: Queue) -> Self {
        let kind = DemoAppKind::detect(project_dir);
        let db_path = project_dir.join(".lyn-demo.db");
        let db = Connection::open_sqlite(&db_path.to_string_lossy(), true).ok();

        let (kanban_eng, roster_eng, coop_eng) = match kind {
            DemoAppKind::Kanban => (
                Some(kanban::KanbanEngine::open(db.clone(), project_dir, live, queue)),
                None,
                None,
            ),
            DemoAppKind::Roster => (
                None,
                Some(roster::RosterEngine::open(db.clone(), project_dir, live, queue)),
                None,
            ),
            DemoAppKind::Coop => (
                None,
                None,
                Some(coop::CoopEngine::open(db.clone(), project_dir, live, queue)),
            ),
            _ => (None, None, None),
        };

        let rt = Self {
            kind,
            project_dir: project_dir.to_path_buf(),
            db,
            kanban: kanban_eng,
            roster: roster_eng,
            coop: coop_eng,
            fallback: Arc::new(Mutex::new(FallbackCounters {
                cart: 0,
                tasks_open: 4,
                tasks_done: 2,
                shifts_open: 3,
                shifts_assigned: 18,
                roster_pending: 2,
                coop_savings: 28500,
                coop_pending: 2,
            })),
        };
        if matches!(kind, DemoAppKind::Taskboard | DemoAppKind::Generic | DemoAppKind::Site) {
            rt.migrate_and_seed_legacy();
        }
        rt
    }

    fn migrate_and_seed_legacy(&self) {
        let Some(db) = &self.db else { return };
        let _ = db.exec(
            r#"
            CREATE TABLE IF NOT EXISTS site_products (
                sku TEXT PRIMARY KEY,
                name TEXT NOT NULL,
                category TEXT NOT NULL,
                price_usd REAL NOT NULL,
                stock INTEGER NOT NULL
            );
            CREATE TABLE IF NOT EXISTS site_cart (
                sku TEXT PRIMARY KEY,
                qty INTEGER NOT NULL DEFAULT 0
            );
            INSERT OR IGNORE INTO site_products VALUES
                ('green-tea', 'Green tea', 'Tea', 4.50, 44),
                ('black-tea', 'Black tea', 'Tea', 3.90, 60),
                ('mug', 'Mug', 'Ceramics', 12.00, 12),
                ('teapot', 'Teapot', 'Ceramics', 34.00, 18);

            CREATE TABLE IF NOT EXISTS tasks (
                id INTEGER PRIMARY KEY AUTOINCREMENT,
                title TEXT NOT NULL,
                priority TEXT NOT NULL DEFAULT 'medium',
                col TEXT NOT NULL DEFAULT 'todo'
            );

            CREATE TABLE IF NOT EXISTS roster_shifts (
                id INTEGER PRIMARY KEY AUTOINCREMENT,
                dept TEXT NOT NULL,
                shift_type TEXT NOT NULL,
                role TEXT NOT NULL,
                status TEXT NOT NULL DEFAULT 'open'
            );
            CREATE TABLE IF NOT EXISTS roster_requests (
                id INTEGER PRIMARY KEY AUTOINCREMENT,
                clinician TEXT NOT NULL,
                dept TEXT NOT NULL,
                summary TEXT NOT NULL,
                status TEXT NOT NULL DEFAULT 'pending'
            );

            CREATE TABLE IF NOT EXISTS coop_members (
                id INTEGER PRIMARY KEY,
                code TEXT NOT NULL,
                name TEXT NOT NULL,
                role TEXT NOT NULL,
                share_capital INTEGER NOT NULL,
                savings_php INTEGER NOT NULL,
                loan_balance INTEGER NOT NULL
            );
            CREATE TABLE IF NOT EXISTS coop_loans (
                id INTEGER PRIMARY KEY AUTOINCREMENT,
                member TEXT NOT NULL,
                purpose TEXT NOT NULL,
                principal_php INTEGER NOT NULL,
                months INTEGER NOT NULL,
                status TEXT NOT NULL DEFAULT 'pending'
            );
            INSERT OR IGNORE INTO coop_members VALUES
                (1, 'BC-1042', 'Maria Santos', 'Credit Committee', 45000, 28500, 15000),
                (2, 'BC-1088', 'Juan Dela Cruz', 'Member', 22000, 14200, 15000),
                (3, 'BC-1003', 'Elena Reyes', 'Treasurer', 80000, 64000, 0);
            "#,
        );

        if db.scalar_int("SELECT COUNT(*) FROM tasks", &[]).unwrap_or(1) == 0 {
            let _ = db.exec(
                r#"INSERT INTO tasks (title, priority, col) VALUES
                    ('Compile .lynrs JSX to native Rust', 'high', 'todo'),
                    ('Add SQLite WAL migration runner', 'medium', 'todo'),
                    ('Stream push SSE HMR on save', 'high', 'doing'),
                    ('Zero-dependency AWS SigV4 S3Disk', 'low', 'done'),
                    ('Granular RBAC 7 SQL tables & Admin UI', 'medium', 'done');"#,
            );
        }
        if db.scalar_int("SELECT COUNT(*) FROM roster_shifts", &[]).unwrap_or(1) == 0 {
            let _ = db.exec(
                r#"INSERT INTO roster_shifts (id, dept, shift_type, role, status) VALUES
                    (101, 'ER', 'night', 'Trauma Triage Nurse', 'open'),
                    (102, 'ICU', 'day', 'Critical Care RN', 'open'),
                    (103, 'PEDS', 'evening', 'Pediatric Specialist', 'open'),
                    (201, 'ER', 'day', 'Charge Nurse', 'assigned'),
                    (202, 'ICU', 'night', 'Respiratory Therapist', 'assigned'),
                    (203, 'SURG', 'day', 'OR Scrub Nurse', 'assigned');"#,
            );
        }
        if db.scalar_int("SELECT COUNT(*) FROM roster_requests", &[]).unwrap_or(1) == 0 {
            let _ = db.exec(
                r#"INSERT INTO roster_requests (clinician, dept, summary, status) VALUES
                    ('Dr. Elena Vance', 'ER', 'Swap Tue Night with Nurse Marcus Chen', 'pending'),
                    ('Nurse Priya Patel', 'ICU', 'PTO request for Fri Day Shift', 'pending');"#,
            );
        }
        if db.scalar_int("SELECT COUNT(*) FROM coop_loans", &[]).unwrap_or(1) == 0 {
            let _ = db.exec(
                r#"INSERT INTO coop_loans (member, purpose, principal_php, months, status) VALUES
                    ('Juan Dela Cruz', 'Solar Inverter Install', 45000, 12, 'pending'),
                    ('Maria Santos', 'Equipment Upgrade', 30000, 6, 'pending');"#,
            );
        }
    }

    /// Computes live SSR state/props/redirect/404 for the current page request.
    pub fn prepare_page(&self, route_path: &str, req: &Request) -> PageSsrDecision {
        match self.kind {
            DemoAppKind::Site => site::prepare_page(route_path, req),
            DemoAppKind::Kanban => self
                .kanban
                .as_ref()
                .map(|k| k.prepare_page(route_path, req))
                .unwrap_or_else(|| PageSsrDecision::Render(PageSsrData::default())),
            DemoAppKind::Roster => self
                .roster
                .as_ref()
                .map(|r| r.prepare_page(route_path, req))
                .unwrap_or_else(|| PageSsrDecision::Render(PageSsrData::default())),
            DemoAppKind::Coop => self
                .coop
                .as_ref()
                .map(|c| c.prepare_page(route_path, req))
                .unwrap_or_else(|| PageSsrDecision::Render(PageSsrData::default())),
            DemoAppKind::Taskboard | DemoAppKind::Generic => {
                let mut data = PageSsrData::default();
                data.page_state = self.ssr_state_overrides();
                PageSsrDecision::Render(data)
            }
        }
    }

    pub fn ssr_state_overrides(&self) -> BTreeMap<String, Json> {
        let mut map = BTreeMap::new();
        if let Some(db) = &self.db {
            let cart = db.scalar_int("SELECT COALESCE(SUM(qty), 0) FROM site_cart", &[]).unwrap_or(0);
            let open_tasks = db.scalar_int("SELECT COUNT(*) FROM tasks WHERE col != 'done'", &[]).unwrap_or(3);
            let done_tasks = db.scalar_int("SELECT COUNT(*) FROM tasks WHERE col = 'done'", &[]).unwrap_or(2);
            let open_shifts = db.scalar_int("SELECT COUNT(*) FROM roster_shifts WHERE status = 'open'", &[]).unwrap_or(3);
            let assigned_shifts = db.scalar_int("SELECT COUNT(*) FROM roster_shifts WHERE status = 'assigned'", &[]).unwrap_or(3);
            let pending_reqs = db.scalar_int("SELECT COUNT(*) FROM roster_requests WHERE status = 'pending'", &[]).unwrap_or(2);
            let savings = db.scalar_int("SELECT savings_php FROM coop_members WHERE id = 1", &[]).unwrap_or(28500);
            let pending_loans = db.scalar_int("SELECT COUNT(*) FROM coop_loans WHERE status = 'pending'", &[]).unwrap_or(2);

            map.insert("in_cart".into(), Json::Int(cart));
            map.insert("open_count".into(), Json::Int(open_tasks));
            map.insert("done_count".into(), Json::Int(done_tasks));
            map.insert("open_shifts".into(), Json::Int(open_shifts));
            map.insert("assigned_shifts".into(), Json::Int(assigned_shifts));
            map.insert("pending_requests".into(), Json::Int(pending_reqs));
            map.insert("savings_balance".into(), Json::Int(savings));
            map.insert("pending_loans".into(), Json::Int(pending_loans));
        }
        map
    }

    /// Wires app-specific RPCs, REST endpoints, Admin panels, and RBAC roles onto `app` & `admin`.
    pub fn wire(&self, app: &mut App, admin: &AdminPanel, perms: &Permissions) {
        // Seed default RBAC roles if empty
        let (role_cnt, _, _) = perms.summary();
        if role_cnt == 0 {
            if let Ok(r) = perms.create_role("Administrator", "admin", "Full workspace access") {
                let _ = perms.set_role_permissions(r.id, vec!["*".into()]);
                let _ = perms.assign_role_to_user("admin@localhost", r.id);
            }
            if let Ok(r) = perms.create_role("Operator", "operator", "Day-to-day operational permissions") {
                let _ = perms.set_role_permissions(
                    r.id,
                    vec!["shop.view".into(), "tasks.*".into(), "roster.*".into(), "coop.*".into()],
                );
                let _ = perms.assign_role_to_user("dev@localhost", r.id);
            }
        }

        // Delegate to specialized showcase engine when running one of the flagship apps
        match self.kind {
            DemoAppKind::Kanban => {
                if let Some(k) = &self.kanban {
                    k.wire(app, admin, perms);
                }
                return;
            }
            DemoAppKind::Roster => {
                if let Some(r) = &self.roster {
                    r.wire(app, admin, perms);
                }
                return;
            }
            DemoAppKind::Coop => {
                if let Some(c) = &self.coop {
                    c.wire(app, admin, perms);
                }
                return;
            }
            DemoAppKind::Site => {
                app.get("/api/health", |_| {
                    Response::json(200, &Json::from_pairs([("ok", Json::Bool(true)), ("app", Json::from("Tea shop"))]))
                });
                app.get("/api/catalog", |_| Response::json(200, &site::catalog_json()));
                return;
            }
            DemoAppKind::Taskboard | DemoAppKind::Generic => {}
        }

        // Legacy / TaskBoard / Starter RPCs & endpoints
        {
            let rt = self.clone();
            app.rpc.register_fn("save_name", move |_, args| {
                let name = args.first().and_then(Json::as_str).unwrap_or("World");
                Ok(Json::from(format!("Saved {}!", name.to_uppercase())))
            });
            app.rpc.register_fn("add_to_cart", move |_, args| {
                let sku = args.first().and_then(Json::as_str).unwrap_or("green-tea");
                let qty = args.get(1).and_then(Json::as_i64).unwrap_or(1).max(1);
                if let Some(db) = &rt.db {
                    let _ = db.execute(
                        "INSERT INTO site_cart (sku, qty) VALUES (?, ?) ON CONFLICT(sku) DO UPDATE SET qty = qty + excluded.qty",
                        &[SqlValue::from(sku), SqlValue::Int(qty)],
                    );
                    let total = db.scalar_int("SELECT COALESCE(SUM(qty), 0) FROM site_cart", &[]).unwrap_or(qty);
                    return Ok(Json::Int(total));
                }
                let mut fb = rt.fallback.lock().unwrap();
                fb.cart += qty;
                Ok(Json::Int(fb.cart))
            });
        }
        {
            let rt = self.clone();
            app.rpc.register_fn("site_add_to_cart", move |_, args| {
                let sku = args.first().and_then(Json::as_str).unwrap_or("green-tea");
                let qty = args.get(1).and_then(Json::as_i64).unwrap_or(1).max(1);
                if let Some(db) = &rt.db {
                    let _ = db.execute(
                        "INSERT INTO site_cart (sku, qty) VALUES (?, ?) ON CONFLICT(sku) DO UPDATE SET qty = qty + excluded.qty",
                        &[SqlValue::from(sku), SqlValue::Int(qty)],
                    );
                    let total = db.scalar_int("SELECT COALESCE(SUM(qty), 0) FROM site_cart", &[]).unwrap_or(qty);
                    return Ok(Json::Int(total));
                }
                let mut fb = rt.fallback.lock().unwrap();
                fb.cart += qty;
                Ok(Json::Int(fb.cart))
            });
        }
        {
            let rt = self.clone();
            app.rpc.register_fn("create_task", move |_, args| {
                let title = args.first().and_then(Json::as_str).unwrap_or("").trim();
                let prio = args.get(1).and_then(Json::as_str).unwrap_or("medium");
                if title.is_empty() {
                    return Err(RpcError::bad_request("Task title cannot be empty"));
                }
                if let Some(db) = &rt.db {
                    let (_, id) = db
                        .execute(
                            "INSERT INTO tasks (title, priority, col) VALUES (?, ?, 'todo')",
                            &[SqlValue::from(title), SqlValue::from(prio)],
                        )
                        .map_err(|e| RpcError::internal(e))?;
                    return Ok(Json::from(format!("Created task #{}: {}", id, title)));
                }
                rt.fallback.lock().unwrap().tasks_open += 1;
                Ok(Json::from(format!("Created task: {}", title)))
            });
        }
        {
            let rt = self.clone();
            app.rpc.register_fn("move_task", move |_, args| {
                let id = args.first().and_then(Json::as_i64).unwrap_or(1);
                let col = args.get(1).and_then(Json::as_str).unwrap_or("doing");
                if let Some(db) = &rt.db {
                    let _ = db.execute("UPDATE tasks SET col = ? WHERE id = ?", &[SqlValue::from(col), SqlValue::Int(id)]);
                }
                Ok(Json::from(format!("Moved task #{} -> {}", id, col)))
            });
        }
        {
            let rt = self.clone();
            app.rpc.register_fn("delete_task", move |_, args| {
                let id = args.first().and_then(Json::as_i64).unwrap_or(1);
                if let Some(db) = &rt.db {
                    let _ = db.execute("DELETE FROM tasks WHERE id = ?", &[SqlValue::Int(id)]);
                }
                Ok(Json::Int(id))
            });
        }
        app.rpc.register_fn("compute_sprint_velocity", |_, args| {
            let sprint_id = args.first().and_then(Json::as_i64).unwrap_or(1);
            Ok(Json::Int(sprint_id * 13))
        });
        {
            let rt = self.clone();
            app.rpc.register_fn("claim_shift", move |_, args| {
                let id = args.first().and_then(Json::as_i64).unwrap_or(101);
                if let Some(db) = &rt.db {
                    let _ = db.execute("UPDATE roster_shifts SET status = 'assigned' WHERE id = ?", &[SqlValue::Int(id)]);
                } else {
                    let mut fb = rt.fallback.lock().unwrap();
                    fb.shifts_open = (fb.shifts_open - 1).max(0);
                    fb.shifts_assigned += 1;
                }
                Ok(Json::from(format!("Claimed shift #{}", id)))
            });
        }
        {
            let rt = self.clone();
            app.rpc.register_fn("decide_request", move |_, args| {
                let id = args.first().and_then(Json::as_i64).unwrap_or(1);
                let decision = args.get(1).and_then(Json::as_str).unwrap_or("approved");
                if let Some(db) = &rt.db {
                    let _ = db.execute("UPDATE roster_requests SET status = ? WHERE id = ?", &[SqlValue::from(decision), SqlValue::Int(id)]);
                } else {
                    let mut fb = rt.fallback.lock().unwrap();
                    fb.roster_pending = (fb.roster_pending - 1).max(0);
                }
                Ok(Json::from(format!("Request #{} {}", id, decision)))
            });
        }
        {
            let rt = self.clone();
            app.rpc.register_fn("deposit_savings", move |_, args| {
                let amount = args.first().and_then(Json::as_i64).unwrap_or(1000).max(1);
                if let Some(db) = &rt.db {
                    let _ = db.execute(
                        "UPDATE coop_members SET savings_php = savings_php + ? WHERE id = 1",
                        &[SqlValue::Int(amount)],
                    );
                    let bal = db.scalar_int("SELECT savings_php FROM coop_members WHERE id = 1", &[]).unwrap_or(28500);
                    return Ok(Json::Int(bal));
                }
                let mut fb = rt.fallback.lock().unwrap();
                fb.coop_savings += amount;
                Ok(Json::Int(fb.coop_savings))
            });
        }
        {
            let rt = self.clone();
            app.rpc.register_fn("approve_loan", move |_, args| {
                let id = args.first().and_then(Json::as_i64).unwrap_or(1);
                if let Some(db) = &rt.db {
                    let _ = db.execute("UPDATE coop_loans SET status = 'approved' WHERE id = ?", &[SqlValue::Int(id)]);
                } else {
                    let mut fb = rt.fallback.lock().unwrap();
                    fb.coop_pending = (fb.coop_pending - 1).max(0);
                }
                Ok(Json::from(format!("Approved loan #{}", id)))
            });
        }

        // JSON API endpoints (H-04: never leak version!)
        app.get("/api/health", |_| {
            Response::json(200, &Json::from_pairs([("ok", Json::Bool(true)), ("status", Json::from("healthy"))]))
        });
        app.post("/api/upload", |req| {
            let count = req.files.len();
            let mut list = Vec::new();
            for f in &req.files {
                list.push(Json::from_pairs([
                    ("name", Json::from(f.original_name.as_str())),
                    ("mime", Json::from(f.sniffed_mime.as_str())),
                    ("ext", Json::from(f.safe_extension())),
                    ("bytes", Json::Int(f.size() as i64)),
                ]));
            }
            Response::json(200, &Json::from_pairs([("ok", Json::Bool(true)), ("count", Json::Int(count as i64)), ("files", Json::Array(list))]))
        });
        {
            let rt = self.clone();
            app.get("/api/v1/summary", move |_| {
                let members = rt.db.as_ref().and_then(|d| d.scalar_int("SELECT COUNT(*) FROM coop_members", &[]).ok()).unwrap_or(3);
                let pending = rt.db.as_ref().and_then(|d| d.scalar_int("SELECT COUNT(*) FROM coop_loans WHERE status = 'pending'", &[]).ok()).unwrap_or(2);
                Response::json(200, &Json::from_pairs([("ok", Json::Bool(true)), ("members", Json::Int(members)), ("pendingLoans", Json::Int(pending))]))
            });
        }
        {
            let rt = self.clone();
            app.get("/api/roster/forecast", move |_| {
                let open = rt.db.as_ref().and_then(|d| d.scalar_int("SELECT COUNT(*) FROM roster_shifts WHERE status = 'open'", &[]).ok()).unwrap_or(3);
                Response::json(200, &Json::from_pairs([("ok", Json::Bool(true)), ("openShifts", Json::Int(open)), ("coveragePct", Json::Int(91))]))
            });
        }

        // Default Admin Console panels for TaskBoard / generic projects
        admin.register_group(AdminGroupMeta {
            name: "Operations".into(),
            icon: "stats".into(),
            order: 10,
            description: "Live KPIs, SQLite tables, CSV import, and operational actions.".into(),
        });

        {
            let rt = self.clone();
            admin.register(AdminItem {
                id: "ops_kpis".into(),
                group: "Operations".into(),
                panel_type: AdminPanelType::Stats,
                title: "Platform Overview KPIs".into(),
                description: "Real-time row counts across Store, TaskBoard, ShiftGrid, and BayaniCoop.".into(),
                icon: "stats".into(),
                order: 1,
                columns: vec![],
                confirm: None,
                danger: false,
                ability: None,
                submit_label: String::new(),
                auto_load: true,
                kind: "admin_rpc".into(),
                method: "POST".into(),
                path: None,
                fn_name: "ops_kpis".into(),
                source: "builtin".into(),
                handler: Arc::new(move |_, _| {
                    let s = rt.ssr_state_overrides();
                    Ok(Json::Array(vec![
                        Json::from_pairs([("label", Json::from("Open Tasks")), ("value", s.get("open_count").cloned().unwrap_or(Json::Int(0)))]),
                        Json::from_pairs([("label", Json::from("Done Tasks")), ("value", s.get("done_count").cloned().unwrap_or(Json::Int(0)))]),
                        Json::from_pairs([("label", Json::from("Open Shifts")), ("value", s.get("open_shifts").cloned().unwrap_or(Json::Int(0)))]),
                        Json::from_pairs([("label", Json::from("Pending Loans")), ("value", s.get("pending_loans").cloned().unwrap_or(Json::Int(0)))]),
                    ]))
                }),
            });
        }
        {
            let rt = self.clone();
            admin.register(AdminItem {
                id: "tasks_table".into(),
                group: "Operations".into(),
                panel_type: AdminPanelType::Table,
                title: "Sprint Tasks".into(),
                description: "All tasks persisted in SQLite.".into(),
                icon: "table".into(),
                order: 2,
                columns: vec!["id".into(), "title".into(), "priority".into(), "col".into()],
                confirm: None,
                danger: false,
                ability: None,
                submit_label: String::new(),
                auto_load: true,
                kind: "admin_rpc".into(),
                method: "POST".into(),
                path: None,
                fn_name: "tasks_table".into(),
                source: "builtin".into(),
                handler: Arc::new(move |_, _| {
                    if let Some(db) = &rt.db {
                        let rows = db.query("SELECT id, title, priority, col FROM tasks ORDER BY id DESC", &[])?;
                        return Ok(Json::Array(rows.iter().map(row_to_json).collect()));
                    }
                    Ok(Json::array())
                }),
            });
        }
        {
            let rt = self.clone();
            admin.register(AdminItem {
                id: "tasks_csv_import".into(),
                group: "Operations".into(),
                panel_type: AdminPanelType::ImportCsv,
                title: "Bulk Import Tasks (CSV)".into(),
                description: "RFC-4180 CSV import with columns: title,priority,col".into(),
                icon: "import".into(),
                order: 3,
                columns: vec!["title".into(), "priority".into(), "col".into()],
                confirm: None,
                danger: false,
                ability: None,
                submit_label: "Import CSV".into(),
                auto_load: false,
                kind: "admin_rpc".into(),
                method: "POST".into(),
                path: None,
                fn_name: "tasks_csv_import".into(),
                source: "builtin".into(),
                handler: Arc::new(move |_, params| {
                    let csv = params.get("csv").and_then(Json::as_str).unwrap_or("");
                    let rows = parse_csv_rfc4180(csv);
                    let mut imported = 0i64;
                    if let Some(db) = &rt.db {
                        for r in rows.iter().skip(1) {
                            let title = r.first().map(String::as_str).unwrap_or("").trim();
                            if title.is_empty() {
                                continue;
                            }
                            let prio = r.get(1).map(String::as_str).unwrap_or("medium");
                            let col = r.get(2).map(String::as_str).unwrap_or("todo");
                            let _ = db.execute(
                                "INSERT INTO tasks (title, priority, col) VALUES (?, ?, ?)",
                                &[SqlValue::from(title), SqlValue::from(prio), SqlValue::from(col)],
                            );
                            imported += 1;
                        }
                    }
                    Ok(Json::from_pairs([("imported", Json::Int(imported))]))
                }),
            });
        }
    }
}
