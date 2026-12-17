//! Full-stack SprintFlow Kanban & Project Management backend engine — exact parity with `phpeir/examples/kanban`.
//!
//! Includes:
//! - 8 SQLite tables (`users`, `projects`, `columns`, `sprints`, `tasks`, `task_comments`, `task_attachments`, `activities`)
//! - Exact rich seed data: 6 members, 3 projects (`SFL`, `API`, `MOB`), 5 columns/project, 5 sprints, 26 tasks, comments & activity
//! - Deterministic transactional drag-and-drop across columns & card-over-card reordering with WIP limit detection
//! - Multipart attachment upload + LocalDisk storage + safe download route
//! - Durable Queue jobs (`auto_balance` & `export_csv`) with live `job_progress` & RFC-4180 CSV download
//! - Dev Mailer workload digest + Scheduled Cron tasks (`Schedule`)
//! - Session persona cookie auth (`sprintflow_uid`) + Granular RBAC permissions + Admin Console panels

use std::collections::BTreeMap;
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex};

use crate::admin::{parse_csv_rfc4180, AdminGroupMeta, AdminItem, AdminPanel};
use crate::auth::Permissions;
use crate::compiler::AdminPanelType;
use crate::crypto::{hash_password, verify_password};
use crate::db::{Connection, SqlValue};
use crate::demo::{add_days_ymd, format_ts_short, now_ts, today_ymd, PageSsrData, PageSsrDecision};
use crate::http::{set_rpc_cookie, App, Request, Response, RpcError};
use crate::json::Json;
use crate::live::LiveHub;
use crate::queue::{DispatchOptions, Queue};
use crate::storage::{Disk, LocalDisk};

const COOKIE_NAME: &str = "sprintflow_uid";

#[derive(Clone)]
pub struct KanbanEngine {
    db: Option<Connection>,
    storage: LocalDisk,
    live: LiveHub,
    queue: Queue,
    digests: Arc<Mutex<Vec<String>>>,
    #[allow(dead_code)]
    project_dir: PathBuf,
}

impl KanbanEngine {
    pub fn open(db: Option<Connection>, project_dir: &Path, live: LiveHub, queue: Queue) -> Self {
        let storage_dir = project_dir.join("data/storage");
        let storage = LocalDisk::new(&storage_dir, Some("sprintflow-local-secret".to_string()))
            .unwrap_or_else(|_| LocalDisk::new(std::env::temp_dir().join("lyn-sf-storage"), None).expect("temp storage"));
        let eng = Self {
            db,
            storage,
            live,
            queue,
            digests: Arc::new(Mutex::new(Vec::new())),
            project_dir: project_dir.to_path_buf(),
        };
        eng.migrate_and_seed();
        eng.register_queue_handlers();
        eng
    }

    fn register_queue_handlers(&self) {
        let eng1 = self.clone();
        self.queue.register("kanban:auto_balance", move |job, payload| {
            eng1.run_auto_balance_job(job.job_id, payload)
        });
        let eng2 = self.clone();
        self.queue.register("kanban:export_csv", move |job, payload| {
            eng2.run_export_csv_job(job.job_id, payload)
        });
    }

    fn migrate_and_seed(&self) {
        let Some(db) = &self.db else { return };
        let _ = db.exec(
            r#"
            CREATE TABLE IF NOT EXISTS users (
                id INTEGER PRIMARY KEY AUTOINCREMENT,
                name TEXT NOT NULL,
                email TEXT NOT NULL UNIQUE,
                password_hash TEXT NOT NULL,
                role TEXT NOT NULL DEFAULT 'member',
                title TEXT NOT NULL,
                avatar_color TEXT NOT NULL DEFAULT '#6366f1',
                capacity_pts INTEGER NOT NULL DEFAULT 20
            );
            CREATE TABLE IF NOT EXISTS projects (
                id INTEGER PRIMARY KEY AUTOINCREMENT,
                code TEXT NOT NULL UNIQUE,
                name TEXT NOT NULL,
                description TEXT NOT NULL DEFAULT '',
                color TEXT NOT NULL DEFAULT '#6366f1',
                lead_id INTEGER,
                next_seq INTEGER NOT NULL DEFAULT 101,
                created_at INTEGER NOT NULL
            );
            CREATE TABLE IF NOT EXISTS columns (
                id INTEGER PRIMARY KEY AUTOINCREMENT,
                project_id INTEGER NOT NULL,
                slug TEXT NOT NULL,
                name TEXT NOT NULL,
                color TEXT NOT NULL DEFAULT '#64748b',
                wip_limit INTEGER NOT NULL DEFAULT 0,
                position INTEGER NOT NULL DEFAULT 0,
                is_done INTEGER NOT NULL DEFAULT 0
            );
            CREATE INDEX IF NOT EXISTS idx_columns_proj_pos ON columns(project_id, position);
            CREATE TABLE IF NOT EXISTS sprints (
                id INTEGER PRIMARY KEY AUTOINCREMENT,
                project_id INTEGER NOT NULL,
                name TEXT NOT NULL,
                goal TEXT NOT NULL DEFAULT '',
                start_date TEXT NOT NULL,
                end_date TEXT NOT NULL,
                status TEXT NOT NULL DEFAULT 'planned'
            );
            CREATE TABLE IF NOT EXISTS tasks (
                id INTEGER PRIMARY KEY AUTOINCREMENT,
                project_id INTEGER NOT NULL,
                column_id INTEGER NOT NULL,
                sprint_id INTEGER,
                code TEXT NOT NULL UNIQUE,
                title TEXT NOT NULL,
                description TEXT NOT NULL DEFAULT '',
                priority TEXT NOT NULL DEFAULT 'medium',
                type TEXT NOT NULL DEFAULT 'feature',
                story_points INTEGER NOT NULL DEFAULT 3,
                assignee_id INTEGER,
                reporter_id INTEGER,
                due_date TEXT,
                labels TEXT NOT NULL DEFAULT '',
                position INTEGER NOT NULL DEFAULT 0,
                checklist_json TEXT NOT NULL DEFAULT '[]',
                created_at INTEGER NOT NULL,
                updated_at INTEGER NOT NULL
            );
            CREATE INDEX IF NOT EXISTS idx_tasks_col ON tasks(project_id, column_id, position);
            CREATE TABLE IF NOT EXISTS task_comments (
                id INTEGER PRIMARY KEY AUTOINCREMENT,
                task_id INTEGER NOT NULL,
                user_id INTEGER NOT NULL,
                body TEXT NOT NULL,
                created_at INTEGER NOT NULL
            );
            CREATE TABLE IF NOT EXISTS task_attachments (
                id INTEGER PRIMARY KEY AUTOINCREMENT,
                task_id INTEGER NOT NULL,
                user_id INTEGER NOT NULL,
                file_name TEXT NOT NULL,
                storage_path TEXT NOT NULL,
                mime_type TEXT NOT NULL,
                size_bytes INTEGER NOT NULL DEFAULT 0,
                created_at INTEGER NOT NULL
            );
            CREATE TABLE IF NOT EXISTS activities (
                id INTEGER PRIMARY KEY AUTOINCREMENT,
                project_id INTEGER NOT NULL,
                task_id INTEGER,
                actor_name TEXT NOT NULL,
                action TEXT NOT NULL,
                summary TEXT NOT NULL,
                created_at INTEGER NOT NULL
            );
            "#,
        );

        if db.scalar_int("SELECT COUNT(*) FROM users", &[]).unwrap_or(1) > 0 {
            return;
        }

        let now = now_ts();
        let today = today_ymd();
        let d = |delta: i64| add_days_ymd(&today, delta);
        let pw = hash_password("demo1234", 10_000).unwrap_or_else(|_| "demo1234".to_string());

        let user_specs = [
            ("Maya Lin", "maya@sprintflow.io", "admin", "VP of Engineering", "#6366f1", 18),
            ("Jordan Cruz", "jordan@sprintflow.io", "lead", "Staff Backend Eng", "#0ea5e9", 24),
            ("Aisha Patel", "aisha@sprintflow.io", "lead", "Design Systems Lead", "#ec4899", 20),
            ("Lucas Meyer", "lucas@sprintflow.io", "member", "Full-Stack Engineer", "#10b981", 22),
            ("Nadia Kim", "nadia@sprintflow.io", "member", "Platform & SRE", "#f59e0b", 20),
            ("Rafael Silva", "rafael@sprintflow.io", "member", "QA & Automation", "#8b5cf6", 16),
        ];
        let mut uid_by_email: BTreeMap<&str, i64> = BTreeMap::new();
        for (name, email, role, title, color, cap) in user_specs {
            let (_, id) = db
                .execute(
                    "INSERT INTO users (name, email, password_hash, role, title, avatar_color, capacity_pts) VALUES (?,?,?,?,?,?,?)",
                    &[
                        SqlValue::from(name),
                        SqlValue::from(email),
                        SqlValue::from(pw.as_str()),
                        SqlValue::from(role),
                        SqlValue::from(title),
                        SqlValue::from(color),
                        SqlValue::Int(cap),
                    ],
                )
                .unwrap_or((0, 0));
            uid_by_email.insert(email, id);
        }

        // Projects
        let (_, p_sfl) = db
            .execute(
                "INSERT INTO projects (code, name, description, color, lead_id, next_seq, created_at) VALUES (?,?,?,?,?,?,?)",
                &[
                    SqlValue::from("SFL"),
                    SqlValue::from("SprintFlow Core"),
                    SqlValue::from("Core web platform, Kanban board, realtime sync, and billing workflows."),
                    SqlValue::from("#6366f1"),
                    SqlValue::Int(uid_by_email["maya@sprintflow.io"]),
                    SqlValue::Int(117),
                    SqlValue::Int(now - 86400 * 30),
                ],
            )
            .unwrap_or((0, 1));
        let (_, p_api) = db
            .execute(
                "INSERT INTO projects (code, name, description, color, lead_id, next_seq, created_at) VALUES (?,?,?,?,?,?,?)",
                &[
                    SqlValue::from("API"),
                    SqlValue::from("Realtime API & Edge"),
                    SqlValue::from("High-throughput Redis/Mercure pub-sub gateway, OAuth PKCE, and webhook workers."),
                    SqlValue::from("#0ea5e9"),
                    SqlValue::Int(uid_by_email["jordan@sprintflow.io"]),
                    SqlValue::Int(209),
                    SqlValue::Int(now - 86400 * 20),
                ],
            )
            .unwrap_or((0, 2));
        let (_, p_mob) = db
            .execute(
                "INSERT INTO projects (code, name, description, color, lead_id, next_seq, created_at) VALUES (?,?,?,?,?,?,?)",
                &[
                    SqlValue::from("MOB"),
                    SqlValue::from("Mobile Companion"),
                    SqlValue::from("Offline-first PWA, push notifications, and quick sprint triage."),
                    SqlValue::from("#10b981"),
                    SqlValue::Int(uid_by_email["aisha@sprintflow.io"]),
                    SqlValue::Int(305),
                    SqlValue::Int(now - 86400 * 10),
                ],
            )
            .unwrap_or((0, 3));

        let mk_cols = |pid: i64| -> BTreeMap<&'static str, i64> {
            let defs = [
                ("backlog", "Backlog", "#64748b", 0, 10, 0),
                ("todo", "Ready", "#3b82f6", 5, 20, 0),
                ("in_progress", "In Progress", "#f59e0b", 3, 30, 0),
                ("review", "In Review", "#8b5cf6", 3, 40, 0),
                ("done", "Done", "#10b981", 0, 50, 1),
            ];
            let mut m = BTreeMap::new();
            for (slug, name, color, wip, pos, done) in defs {
                let (_, cid) = db
                    .execute(
                        "INSERT INTO columns (project_id, slug, name, color, wip_limit, position, is_done) VALUES (?,?,?,?,?,?,?)",
                        &[
                            SqlValue::Int(pid),
                            SqlValue::from(slug),
                            SqlValue::from(name),
                            SqlValue::from(color),
                            SqlValue::Int(wip),
                            SqlValue::Int(pos),
                            SqlValue::Int(done),
                        ],
                    )
                    .unwrap_or((0, 0));
                m.insert(slug, cid);
            }
            m
        };
        let c_sfl = mk_cols(p_sfl);
        let c_api = mk_cols(p_api);
        let c_mob = mk_cols(p_mob);

        // Sprints
        let ins_sprint = |pid: i64, name: &str, goal: &str, start: String, end: String, status: &str| -> i64 {
            db.execute(
                "INSERT INTO sprints (project_id, name, goal, start_date, end_date, status) VALUES (?,?,?,?,?,?)",
                &[
                    SqlValue::Int(pid),
                    SqlValue::from(name),
                    SqlValue::from(goal),
                    SqlValue::from(start),
                    SqlValue::from(end),
                    SqlValue::from(status),
                ],
            )
            .map(|(_, id)| id)
            .unwrap_or(0)
        };
        let s_sfl_prev = ins_sprint(p_sfl, "Sprint 13 · Foundations", "Ship auth, migrations, and dark theme", d(-21), d(-8), "completed");
        let s_sfl_act = ins_sprint(p_sfl, "Sprint 14 · Drag-and-Drop v1", "Zero-JS Kanban DnD, live WIP limits & attachment uploads", d(-7), d(6), "active");
        let s_sfl_next = ins_sprint(p_sfl, "Sprint 15 · Enterprise Scale", "S3 presigned uploads, OAuth SSO & custom workflows", d(7), d(20), "planned");
        let s_api_act = ins_sprint(p_api, "Edge Sprint 4 · Mercure Push", "Sub-50ms realtime fan-out on Redis + Mercure", d(-5), d(8), "active");
        let s_mob_act = ins_sprint(p_mob, "Mobile Sprint 2 · Triage UI", "Quick swipe actions & push digest", d(-4), d(9), "active");

        type SeedTask<'a> = (i64, i64, Option<i64>, &'a str, &'a str, &'a str, &'a str, &'a str, i64, Option<&'a str>, &'a str, i64, &'a str, i64, &'a str);
        let seed_tasks: Vec<SeedTask<'_>> = vec![
            // SFL (16 tasks)
            (p_sfl, c_sfl["backlog"], None, "SFL-101", "Custom column color & WIP alert thresholds", "Allow project leads to customize column colors and configure soft vs hard WIP warnings.", "medium", "feature", 5, None, "maya@sprintflow.io", 10, "ux,kanban", 10, r#"[{"text":"Design color palette picker","done":true},{"text":"Persist WIP threshold rule","done":false}]"#),
            (p_sfl, c_sfl["backlog"], Some(s_sfl_next), "SFL-102", "SAML / OIDC workspace SSO provisioning", "Support Okta and Microsoft Entra ID group mapping via Lyn OAuth PKCE.", "high", "feature", 8, None, "maya@sprintflow.io", 14, "auth,enterprise", 20, r#"[{"text":"Configure PKCE S256 verifier","done":true},{"text":"Map group claims to roles","done":false}]"#),
            (p_sfl, c_sfl["backlog"], None, "SFL-103", "Keyboard shortcuts cheat sheet modal", "Press ? to show quick navigation & card triage shortcuts.", "low", "chore", 2, None, "aisha@sprintflow.io", 12, "ux,a11y", 30, "[]"),
            (p_sfl, c_sfl["todo"], Some(s_sfl_act), "SFL-104", "Live attachment progress bar in task drawer", "Wire call() 6th slot $progress to stream XHR upload percentages during multipart uploads.", "high", "feature", 5, Some("lucas@sprintflow.io"), "maya@sprintflow.io", 2, "uploads,frontend", 10, r#"[{"text":"Add UploadedFile validation","done":true},{"text":"Render live <progress> bar","done":true},{"text":"Add download route","done":false}]"#),
            (p_sfl, c_sfl["todo"], Some(s_sfl_act), "SFL-105", "Fix duplicate history step on double-click filter", "Ensure clicking an already active priority chip replaces instead of pushing duplicate URL.", "urgent", "bug", 3, Some("aisha@sprintflow.io"), "rafael@sprintflow.io", 1, "routing,bugfix", 20, r#"[{"text":"Reproduce in Chrome","done":true},{"text":"Add regression test","done":false}]"#),
            (p_sfl, c_sfl["todo"], Some(s_sfl_act), "SFL-106", "Scheduled overdue task digest via Mailer::queue()", "Send daily 08:30 summary email to team leads listing tasks due within 24h.", "medium", "chore", 3, None, "maya@sprintflow.io", 4, "mail,cron", 30, "[]"),
            (p_sfl, c_sfl["todo"], Some(s_sfl_act), "SFL-107", "Audit trail filter by actor and action type", "Let admins filter Insights activity stream by task moves, uploads, and sprint completions.", "low", "feature", 3, Some("rafael@sprintflow.io"), "jordan@sprintflow.io", 5, "analytics", 40, "[]"),
            (p_sfl, c_sfl["in_progress"], Some(s_sfl_act), "SFL-108", "Cross-column & vertical drag-and-drop reordering", "HTML5 draggable cards with drop insertion indicators and atomic SQLite position re-indexing.", "urgent", "feature", 8, Some("lucas@sprintflow.io"), "maya@sprintflow.io", 1, "kanban,core", 10, r#"[{"text":"Column drop targets","done":true},{"text":"Card-over-card insertion line","done":true},{"text":"Atomic DB transaction re-index","done":true},{"text":"Browser E2E drag test","done":false}]"#),
            (p_sfl, c_sfl["in_progress"], Some(s_sfl_act), "SFL-109", "Prevent SQLite busy lock under concurrent drags", "Use BEGIN IMMEDIATE transaction + WAL mode when multiple users reorder cards simultaneously.", "high", "bug", 5, Some("jordan@sprintflow.io"), "nadia@sprintflow.io", -1, "database,perf", 20, r#"[{"text":"Benchmark 32 concurrent workers","done":true},{"text":"Verify 0 lock errors","done":false}]"#),
            (p_sfl, c_sfl["in_progress"], Some(s_sfl_act), "SFL-110", "Dark mode token contrast audit (WCAG AA)", "Verify badges, drop highlights, and priority indicators exceed 4.5:1 contrast in dark theme.", "medium", "chore", 3, Some("aisha@sprintflow.io"), "aisha@sprintflow.io", 3, "design,a11y", 30, r#"[{"text":"Check card surfaces","done":true},{"text":"Tune amber WIP badge","done":false}]"#),
            (p_sfl, c_sfl["review"], Some(s_sfl_act), "SFL-111", "Sprint capacity auto-balancer background job", "Queue handler that assigns unassigned tasks to the least-utilized engineer with live progress.", "high", "feature", 5, Some("jordan@sprintflow.io"), "maya@sprintflow.io", 2, "queue,planning", 10, r#"[{"text":"Write balancing algorithm","done":true},{"text":"Stream job_progress() to UI","done":true}]"#),
            (p_sfl, c_sfl["review"], Some(s_sfl_act), "SFL-112", "CSV export job with signed download link", "Generate RFC 4180 CSV in background queue and store on LocalDisk / S3Disk.", "medium", "feature", 3, Some("nadia@sprintflow.io"), "maya@sprintflow.io", 3, "export,storage", 20, r#"[{"text":"CSV builder","done":true},{"text":"Download endpoint","done":true}]"#),
            (p_sfl, c_sfl["done"], Some(s_sfl_act), "SFL-113", "Zero-JS reactive Page::title() & dark Page::head()", "Update tab title with active filter and swap dark CSS tokens cleanly.", "medium", "feature", 3, Some("aisha@sprintflow.io"), "maya@sprintflow.io", -2, "core,ui", 10, r#"[{"text":"Title binding","done":true},{"text":"Theme-color meta tag","done":true}]"#),
            (p_sfl, c_sfl["done"], Some(s_sfl_act), "SFL-114", "Eliminate async/await from .lynrs event handlers", "Auto-await server calls and wrap external APIs in destructured call().", "high", "spike", 5, Some("jordan@sprintflow.io"), "maya@sprintflow.io", -3, "compiler", 20, r#"[{"text":"Auto-await RPCs","done":true},{"text":"100% call.js coverage","done":true}]"#),
            (p_sfl, c_sfl["done"], Some(s_sfl_prev), "SFL-115", "Subtask checklist & threaded comments", "Add inline checklists and live-synced task discussion inside the drawer.", "medium", "feature", 5, Some("lucas@sprintflow.io"), "aisha@sprintflow.io", -9, "collaboration", 30, r#"[{"text":"Checklist JSON schema","done":true},{"text":"Live comments feed","done":true}]"#),
            (p_sfl, c_sfl["done"], Some(s_sfl_prev), "SFL-116", "End-to-end AppTester + BrowserSession suite", "Automated SSR, upload, RPC, and hydrated DOM regression checks.", "high", "chore", 5, Some("rafael@sprintflow.io"), "maya@sprintflow.io", -8, "testing,ci", 40, r#"[{"text":"HTTP & RPC assertions","done":true},{"text":"Headless DOM clicks","done":true}]"#),
            // API (6 tasks)
            (p_api, c_api["backlog"], None, "API-201", "Rate-limit burst headers (X-RateLimit-Remaining)", "Expose remaining quota and reset epoch on all public REST endpoints.", "medium", "feature", 3, None, "jordan@sprintflow.io", 8, "api,security", 10, "[]"),
            (p_api, c_api["todo"], Some(s_api_act), "API-202", "Redis Pub/Sub transport soak test at 10k msg/s", "Verify zero dropped cursor events under sustained Redis ZADD + PUBLISH load.", "high", "spike", 5, Some("nadia@sprintflow.io"), "jordan@sprintflow.io", 3, "redis,realtime", 10, r#"[{"text":"Write load generator","done":true},{"text":"Capture p99 latency","done":false}]"#),
            (p_api, c_api["in_progress"], Some(s_api_act), "API-203", "Mercure private topic JWT key rotation", "Support dual verification keys during zero-downtime JWT secret rotation.", "urgent", "feature", 5, Some("jordan@sprintflow.io"), "maya@sprintflow.io", 1, "mercure,security", 10, r#"[{"text":"Sign subscriber JWT","done":true},{"text":"Rotate key safely","done":false}]"#),
            (p_api, c_api["review"], Some(s_api_act), "API-204", "AWS SigV4 presigned PUT upload verification", "Validate Content-Length & expiry on direct-to-R2 presigned URLs.", "high", "feature", 5, Some("nadia@sprintflow.io"), "jordan@sprintflow.io", 2, "s3,storage", 10, "[]"),
            (p_api, c_api["done"], Some(s_api_act), "API-205", "Native SSE stream mode on /_lyn/live?stream=1", "Return text/event-stream with Last-Event-ID cursor resumption.", "medium", "feature", 3, Some("jordan@sprintflow.io"), "maya@sprintflow.io", -1, "sse,realtime", 10, "[]"),
            (p_api, c_api["done"], Some(s_api_act), "API-206", "OAuth 2.0 PKCE S256 for GitHub & Google", "Stateless signed state cookie + private GitHub email fallback.", "high", "feature", 5, Some("lucas@sprintflow.io"), "maya@sprintflow.io", -2, "oauth,auth", 20, "[]"),
            // MOB (4 tasks)
            (p_mob, c_mob["todo"], Some(s_mob_act), "MOB-301", "Touch-friendly quick move buttons on mobile cards", "Allow single-tap column transitions alongside desktop drag-and-drop.", "high", "feature", 3, Some("aisha@sprintflow.io"), "maya@sprintflow.io", 4, "mobile,ux", 10, "[]"),
            (p_mob, c_mob["in_progress"], Some(s_mob_act), "MOB-302", "Compact sprint burn widget for small viewports", "Collapse KPI strip cleanly into a 2×2 grid below 720px.", "medium", "feature", 3, Some("aisha@sprintflow.io"), "aisha@sprintflow.io", 2, "responsive", 10, "[]"),
            (p_mob, c_mob["review"], Some(s_mob_act), "MOB-303", "PWA manifest & theme-color sync", "Match dynamic light/dark theme-color meta tag on iOS & Android.", "low", "chore", 2, Some("lucas@sprintflow.io"), "aisha@sprintflow.io", 5, "pwa", 10, "[]"),
            (p_mob, c_mob["done"], Some(s_mob_act), "MOB-304", "Offline empty-state banner", "Surface clear retry button when call() hits network error.", "medium", "bug", 2, Some("rafael@sprintflow.io"), "aisha@sprintflow.io", -1, "offline", 10, "[]"),
        ];

        let mut tid_by_code: BTreeMap<&str, i64> = BTreeMap::new();
        for (pid, cid, sid, code, title, desc, prio, ttype, pts, assign, rep, due_delta, labels, pos, check) in seed_tasks {
            let sid_val = sid.map(SqlValue::Int).unwrap_or(SqlValue::Null);
            let aid_val = assign.and_then(|e| uid_by_email.get(e).copied()).map(SqlValue::Int).unwrap_or(SqlValue::Null);
            let (_, tid) = db
                .execute(
                    "INSERT INTO tasks (project_id, column_id, sprint_id, code, title, description, priority, type, story_points, assignee_id, reporter_id, due_date, labels, position, checklist_json, created_at, updated_at) VALUES (?,?,?,?,?,?,?,?,?,?,?,?,?,?,?,?,?)",
                    &[
                        SqlValue::Int(pid),
                        SqlValue::Int(cid),
                        sid_val,
                        SqlValue::from(code),
                        SqlValue::from(title),
                        SqlValue::from(desc),
                        SqlValue::from(prio),
                        SqlValue::from(ttype),
                        SqlValue::Int(pts),
                        aid_val,
                        SqlValue::Int(uid_by_email[rep]),
                        SqlValue::from(d(due_delta)),
                        SqlValue::from(labels),
                        SqlValue::Int(pos),
                        SqlValue::from(check),
                        SqlValue::Int(now - 86400 * 4),
                        SqlValue::Int(now - 3600),
                    ],
                )
                .unwrap_or((0, 0));
            tid_by_code.insert(code, tid);
        }

        let comments = [
            ("SFL-108", "lucas@sprintflow.io", "Drag-and-drop works smoothly with zero JavaScript files — Lyn-Rust compiles onDragStart/onDragOver/onDrop straight from .lynrs!"),
            ("SFL-108", "maya@sprintflow.io", "Awesome! Make sure dropping between two cards re-indexes positions inside a single SQLite transaction."),
            ("SFL-109", "jordan@sprintflow.io", "Verified WAL + BEGIN IMMEDIATE under wrk 32-connection bursts — zero lock timeouts."),
            ("SFL-104", "aisha@sprintflow.io", "Using the 6th destructured slot progress from call() gives us a live 0–100% progress bar automatically."),
        ];
        for (i, (code, email, body)) in comments.iter().enumerate() {
            if let Some(&tid) = tid_by_code.get(code) {
                let _ = db.execute(
                    "INSERT INTO task_comments (task_id, user_id, body, created_at) VALUES (?,?,?,?)",
                    &[
                        SqlValue::Int(tid),
                        SqlValue::Int(uid_by_email[email]),
                        SqlValue::from(*body),
                        SqlValue::Int(now - 3600 * (6 - i as i64)),
                    ],
                );
            }
        }

        let acts = [
            (p_sfl, tid_by_code.get("SFL-108").copied(), "Lucas Meyer", "moved_task", "Moved SFL-108 (Cross-column & vertical drag-and-drop reordering) in In Progress"),
            (p_sfl, tid_by_code.get("SFL-111").copied(), "Jordan Cruz", "moved_task", "Moved SFL-111 (Sprint capacity auto-balancer background job) in In Review"),
            (p_sfl, tid_by_code.get("SFL-114").copied(), "Jordan Cruz", "moved_task", "Completed SFL-114 (Eliminate async/await from .lynrs event handlers)"),
            (p_api, tid_by_code.get("API-203").copied(), "Jordan Cruz", "created_task", "Created API-203 (Mercure private topic JWT key rotation)"),
        ];
        for (i, (pid, tid, actor, action, summary)) in acts.iter().enumerate() {
            let _ = db.execute(
                "INSERT INTO activities (project_id, task_id, actor_name, action, summary, created_at) VALUES (?,?,?,?,?,?)",
                &[
                    SqlValue::Int(*pid),
                    tid.map(SqlValue::Int).unwrap_or(SqlValue::Null),
                    SqlValue::from(*actor),
                    SqlValue::from(*action),
                    SqlValue::from(*summary),
                    SqlValue::Int(now - 1800 * (5 - i as i64)),
                ],
            );
        }
    }

    fn log_activity(&self, project_id: i64, task_id: Option<i64>, actor: &str, action: &str, summary: &str) {
        if let Some(db) = &self.db {
            let _ = db.execute(
                "INSERT INTO activities (project_id, task_id, actor_name, action, summary, created_at) VALUES (?,?,?,?,?,?)",
                &[
                    SqlValue::Int(project_id),
                    task_id.map(SqlValue::Int).unwrap_or(SqlValue::Null),
                    SqlValue::from(actor),
                    SqlValue::from(action),
                    SqlValue::from(summary),
                    SqlValue::Int(now_ts()),
                ],
            );
        }
    }

    /// Resolves the signed-in SprintFlow user from cookie `sprintflow_uid`.
    /// Defaults to Maya Lin (id=1, Admin) unless explicitly signed out (`sprintflow_uid=0`).
    fn resolve_user(&self, req: &Request) -> Option<Json> {
        let db = self.db.as_ref()?;
        let cookie_val = req.cookie(COOKIE_NAME);
        if cookie_val == Some("0") {
            return None;
        }
        let uid: i64 = cookie_val.and_then(|s| s.parse().ok()).unwrap_or(1);
        let row = db
            .query_one(
                "SELECT id, name, email, role, title, avatar_color, capacity_pts FROM users WHERE id = ?",
                &[SqlValue::Int(uid)],
            )
            .ok()
            .flatten()
            .or_else(|| {
                db.query_one(
                    "SELECT id, name, email, role, title, avatar_color, capacity_pts FROM users ORDER BY id ASC LIMIT 1",
                    &[],
                )
                .ok()
                .flatten()
            })?;
        Some(row_map_to_json(&row))
    }

    fn require_user(&self, req: &Request) -> Result<Json, RpcError> {
        self.resolve_user(req)
            .ok_or_else(|| RpcError::unauthorized("Please sign in to perform this action."))
    }

    fn require_lead(&self, req: &Request) -> Result<Json, RpcError> {
        let u = self.require_user(req)?;
        let role = u.get("role").and_then(Json::as_str).unwrap_or("");
        if role != "admin" && role != "lead" {
            return Err(RpcError::forbidden("Admin or Lead role required."));
        }
        Ok(u)
    }

    fn demo_users(&self) -> Json {
        let Some(db) = &self.db else { return Json::array() };
        let rows = db
            .query(
                "SELECT id, name, email, role, title, avatar_color, capacity_pts FROM users ORDER BY id ASC",
                &[],
            )
            .unwrap_or_default();
        Json::Array(rows.iter().map(row_map_to_json).collect())
    }

    fn list_projects(&self) -> Json {
        let Some(db) = &self.db else { return Json::array() };
        let rows = db
            .query("SELECT id, code, name, description, color FROM projects ORDER BY id ASC", &[])
            .unwrap_or_default();
        let mut out = Vec::new();
        for p in rows {
            let pid = p.get("id").and_then(SqlValue::as_i64).unwrap_or(1);
            let open_count = db
                .scalar_int(
                    "SELECT COUNT(*) FROM tasks t JOIN columns c ON c.id = t.column_id WHERE t.project_id = ? AND c.is_done = 0",
                    &[SqlValue::Int(pid)],
                )
                .unwrap_or(0);
            let mut obj = row_map_to_json(&p);
            obj.insert("open_count", Json::Int(open_count));
            out.push(obj);
        }
        Json::Array(out)
    }

    fn project_metrics_json(&self, project_code: &str) -> Json {
        let Some(db) = &self.db else { return Json::object() };
        let code = project_code.trim().to_uppercase();
        let proj = db
            .query_one("SELECT id, code, name, color FROM projects WHERE code = ?", &[SqlValue::from(code.as_str())])
            .ok()
            .flatten()
            .or_else(|| db.query_one("SELECT id, code, name, color FROM projects ORDER BY id ASC LIMIT 1", &[]).ok().flatten());
        let Some(proj) = proj else { return Json::object() };
        let pid = proj.get("id").and_then(SqlValue::as_i64).unwrap_or(1);
        let cols = db
            .query("SELECT id, name, color, wip_limit, is_done FROM columns WHERE project_id = ? ORDER BY position ASC, id ASC", &[SqlValue::Int(pid)])
            .unwrap_or_default();
        let mut done_ids = std::collections::BTreeSet::new();
        let mut wip_alerts = 0i64;
        let mut col_stats = Vec::new();
        for c in &cols {
            let cid = c.get("id").and_then(SqlValue::as_i64).unwrap_or(0);
            let is_done = c.get("is_done").and_then(SqlValue::as_i64).unwrap_or(0) != 0;
            if is_done {
                done_ids.insert(cid);
            }
            let cnt = db.scalar_int("SELECT COUNT(*) FROM tasks WHERE column_id = ?", &[SqlValue::Int(cid)]).unwrap_or(0);
            let wip = c.get("wip_limit").and_then(SqlValue::as_i64).unwrap_or(0);
            if wip > 0 && cnt > wip {
                wip_alerts += 1;
            }
            col_stats.push(Json::from_pairs([
                ("id", Json::Int(cid)),
                ("name", Json::from(c.get("name").and_then(SqlValue::as_str).unwrap_or(""))),
                ("color", Json::from(c.get("color").and_then(SqlValue::as_str).unwrap_or(""))),
                ("count", Json::Int(cnt)),
                ("wipLimit", Json::Int(wip)),
                ("exceeded", Json::Bool(wip > 0 && cnt > wip)),
            ]));
        }

        let tasks = db
            .query("SELECT column_id, story_points, assignee_id, due_date FROM tasks WHERE project_id = ?", &[SqlValue::Int(pid)])
            .unwrap_or_default();
        let today = today_ymd();
        let mut total_pts = 0i64;
        let mut done_pts = 0i64;
        let mut open_tasks = 0i64;
        let mut done_tasks = 0i64;
        let mut overdue = 0i64;
        let mut unassigned = 0i64;
        for t in &tasks {
            let pts = t.get("story_points").and_then(SqlValue::as_i64).unwrap_or(0);
            let cid = t.get("column_id").and_then(SqlValue::as_i64).unwrap_or(0);
            total_pts += pts;
            if done_ids.contains(&cid) {
                done_pts += pts;
                done_tasks += 1;
            } else {
                open_tasks += 1;
                if matches!(t.get("assignee_id"), None | Some(SqlValue::Null)) {
                    unassigned += 1;
                }
                if let Some(due) = t.get("due_date").and_then(SqlValue::as_str) {
                    if !due.is_empty() && due < today.as_str() {
                        overdue += 1;
                    }
                }
            }
        }
        let pct = if total_pts > 0 { ((done_pts as f64 / total_pts as f64) * 100.0).round() as i64 } else { 0 };
        Json::from_pairs([
            ("projectCode", Json::from(proj.get("code").and_then(SqlValue::as_str).unwrap_or("SFL"))),
            ("projectName", Json::from(proj.get("name").and_then(SqlValue::as_str).unwrap_or("SprintFlow"))),
            ("totalTasks", Json::Int(tasks.len() as i64)),
            ("openTasks", Json::Int(open_tasks)),
            ("doneTasks", Json::Int(done_tasks)),
            ("totalPoints", Json::Int(total_pts)),
            ("donePoints", Json::Int(done_pts)),
            ("completionPct", Json::Int(pct)),
            ("overdueTasks", Json::Int(overdue)),
            ("unassignedTasks", Json::Int(unassigned)),
            ("wipAlerts", Json::Int(wip_alerts)),
            ("columns", Json::Array(col_stats)),
        ])
    }

    fn load_kanban_board(&self, project_code: &str) -> Json {
        let Some(db) = &self.db else { return Json::object() };
        let code = project_code.trim().to_uppercase();
        let proj = db
            .query_one("SELECT id, code, name, description, color FROM projects WHERE code = ?", &[SqlValue::from(code.as_str())])
            .ok()
            .flatten()
            .or_else(|| db.query_one("SELECT id, code, name, description, color FROM projects ORDER BY id ASC LIMIT 1", &[]).ok().flatten());
        let Some(proj) = proj else { return Json::object() };
        let pid = proj.get("id").and_then(SqlValue::as_i64).unwrap_or(1);
        let proj_code = proj.get("code").and_then(SqlValue::as_str).unwrap_or("SFL").to_string();

        let raw_cols = db
            .query("SELECT id, project_id, slug, name, color, wip_limit, position, is_done FROM columns WHERE project_id = ? ORDER BY position ASC, id ASC", &[SqlValue::Int(pid)])
            .unwrap_or_default();
        let col_ids: Vec<i64> = raw_cols.iter().map(|c| c.get("id").and_then(SqlValue::as_i64).unwrap_or(0)).collect();
        let mut columns = Vec::new();
        for (idx, c) in raw_cols.iter().enumerate() {
            let mut obj = row_map_to_json(c);
            let prev_id = if idx > 0 { col_ids[idx - 1] } else { 0 };
            let next_id = if idx + 1 < col_ids.len() { col_ids[idx + 1] } else { 0 };
            obj.insert("is_done", Json::Bool(c.get("is_done").and_then(SqlValue::as_i64).unwrap_or(0) != 0));
            obj.insert("prev_col_id", Json::Int(prev_id));
            obj.insert("next_col_id", Json::Int(next_id));
            columns.push(obj);
        }

        let raw_sprints = db
            .query("SELECT id, project_id, name, goal, start_date, end_date, status FROM sprints WHERE project_id = ? ORDER BY id DESC", &[SqlValue::Int(pid)])
            .unwrap_or_default();
        let mut active_sprint_id = 0i64;
        let sprints: Vec<Json> = raw_sprints
            .iter()
            .map(|s| {
                if s.get("status").and_then(SqlValue::as_str) == Some("active") {
                    active_sprint_id = s.get("id").and_then(SqlValue::as_i64).unwrap_or(0);
                }
                row_map_to_json(s)
            })
            .collect();

        let raw_users = db
            .query("SELECT id, name, email, role, title, avatar_color, capacity_pts FROM users ORDER BY id ASC", &[])
            .unwrap_or_default();
        let mut user_by_id: BTreeMap<i64, (String, String)> = BTreeMap::new();
        let mut users = Vec::new();
        for u in &raw_users {
            let id = u.get("id").and_then(SqlValue::as_i64).unwrap_or(0);
            let name = u.get("name").and_then(SqlValue::as_str).unwrap_or("").to_string();
            let color = u.get("avatar_color").and_then(SqlValue::as_str).unwrap_or("#6366f1").to_string();
            user_by_id.insert(id, (name, color));
            users.push(row_map_to_json(u));
        }

        let raw_tasks = db
            .query(
                "SELECT id, project_id, column_id, sprint_id, code, title, description, priority, type, story_points, assignee_id, due_date, labels, position, checklist_json FROM tasks WHERE project_id = ? ORDER BY position ASC, id ASC",
                &[SqlValue::Int(pid)],
            )
            .unwrap_or_default();
        let today = today_ymd();
        let mut tasks = Vec::new();
        for t in &raw_tasks {
            let tid = t.get("id").and_then(SqlValue::as_i64).unwrap_or(0);
            let aid = t.get("assignee_id").and_then(SqlValue::as_i64).unwrap_or(0);
            let (aname, acolor, ainit) = if let Some((n, col)) = user_by_id.get(&aid) {
                (n.clone(), col.clone(), initials(n))
            } else {
                ("Unassigned".to_string(), "#94a3b8".to_string(), "—".to_string())
            };
            let check_raw = t.get("checklist_json").and_then(SqlValue::as_str).unwrap_or("[]");
            let check_arr = Json::parse(check_raw).ok().and_then(|j| j.as_array().map(|a| a.to_vec())).unwrap_or_default();
            let check_total = check_arr.len() as i64;
            let check_done = check_arr.iter().filter(|x| x.get("done").and_then(Json::as_bool).unwrap_or(false)).count() as i64;
            let comments_count = db.scalar_int("SELECT COUNT(*) FROM task_comments WHERE task_id = ?", &[SqlValue::Int(tid)]).unwrap_or(0);
            let attachments_count = db.scalar_int("SELECT COUNT(*) FROM task_attachments WHERE task_id = ?", &[SqlValue::Int(tid)]).unwrap_or(0);
            let labels_csv = t.get("labels").and_then(SqlValue::as_str).unwrap_or("");
            let labels: Vec<Json> = labels_csv
                .split(',')
                .map(str::trim)
                .filter(|s| !s.is_empty())
                .map(Json::from)
                .collect();
            let due = t.get("due_date").and_then(SqlValue::as_str).unwrap_or("");
            let is_overdue = !due.is_empty() && due < today.as_str();

            tasks.push(Json::from_pairs([
                ("id", Json::Int(tid)),
                ("project_id", Json::Int(pid)),
                ("column_id", Json::Int(t.get("column_id").and_then(SqlValue::as_i64).unwrap_or(0))),
                ("sprint_id", Json::Int(t.get("sprint_id").and_then(SqlValue::as_i64).unwrap_or(0))),
                ("code", Json::from(t.get("code").and_then(SqlValue::as_str).unwrap_or(""))),
                ("title", Json::from(t.get("title").and_then(SqlValue::as_str).unwrap_or(""))),
                ("description", Json::from(t.get("description").and_then(SqlValue::as_str).unwrap_or(""))),
                ("priority", Json::from(t.get("priority").and_then(SqlValue::as_str).unwrap_or("medium"))),
                ("type", Json::from(t.get("type").and_then(SqlValue::as_str).unwrap_or("feature"))),
                ("story_points", Json::Int(t.get("story_points").and_then(SqlValue::as_i64).unwrap_or(3))),
                ("assignee_id", Json::Int(aid)),
                ("assignee_name", Json::from(aname)),
                ("assignee_color", Json::from(acolor)),
                ("assignee_initials", Json::from(ainit)),
                ("due_date", Json::from(due)),
                ("is_overdue", Json::Bool(is_overdue)),
                ("labels_csv", Json::from(labels_csv)),
                ("labels", Json::Array(labels)),
                ("position", Json::Int(t.get("position").and_then(SqlValue::as_i64).unwrap_or(0))),
                ("check_done", Json::Int(check_done)),
                ("check_total", Json::Int(check_total)),
                ("comments_count", Json::Int(comments_count)),
                ("attachments_count", Json::Int(attachments_count)),
            ]));
        }

        let metrics = self.project_metrics_json(&proj_code);
        Json::from_pairs([
            ("project", row_map_to_json(&proj)),
            ("columns", Json::Array(columns)),
            ("sprints", Json::Array(sprints)),
            ("users", Json::Array(users)),
            ("tasks", Json::Array(tasks)),
            ("activeSprintId", Json::Int(active_sprint_id)),
            ("metrics", metrics),
        ])
    }

    fn move_task(&self, task_id: i64, target_col_id: i64, before_task_id: i64, actor: &str) -> Result<Json, RpcError> {
        let db = self.db.as_ref().ok_or_else(|| RpcError::internal("DB unavailable"))?;
        let task = db
            .query_one("SELECT id, project_id, column_id, code, title FROM tasks WHERE id = ?", &[SqlValue::Int(task_id)])
            .map_err(RpcError::internal)?
            .ok_or_else(|| RpcError::not_found("Task not found."))?;
        let target_col = db
            .query_one("SELECT id, project_id, name, wip_limit FROM columns WHERE id = ?", &[SqlValue::Int(target_col_id)])
            .map_err(RpcError::internal)?
            .ok_or_else(|| RpcError::bad_request("Invalid target column."))?;

        let proj_id = task.get("project_id").and_then(SqlValue::as_i64).unwrap_or(0);
        if target_col.get("project_id").and_then(SqlValue::as_i64).unwrap_or(-1) != proj_id {
            return Err(RpcError::bad_request("Invalid target column for this project."));
        }
        let source_col_id = task.get("column_id").and_then(SqlValue::as_i64).unwrap_or(0);
        let now = now_ts();

        let dest_rows = db
            .query("SELECT id FROM tasks WHERE column_id = ? ORDER BY position ASC, id ASC", &[SqlValue::Int(target_col_id)])
            .map_err(RpcError::internal)?;
        let mut dest_ids: Vec<i64> = dest_rows
            .iter()
            .filter_map(|r| r.get("id").and_then(SqlValue::as_i64))
            .filter(|&rid| rid != task_id)
            .collect();

        let mut insert_at = dest_ids.len();
        if before_task_id > 0 && before_task_id != task_id {
            if let Some(pos) = dest_ids.iter().position(|&x| x == before_task_id) {
                insert_at = pos;
            }
        }
        dest_ids.insert(insert_at, task_id);

        for (idx, id) in dest_ids.iter().enumerate() {
            let pos = ((idx + 1) * 10) as i64;
            if *id == task_id {
                let _ = db.execute(
                    "UPDATE tasks SET column_id = ?, position = ?, updated_at = ? WHERE id = ?",
                    &[SqlValue::Int(target_col_id), SqlValue::Int(pos), SqlValue::Int(now), SqlValue::Int(*id)],
                );
            } else {
                let _ = db.execute("UPDATE tasks SET position = ? WHERE id = ?", &[SqlValue::Int(pos), SqlValue::Int(*id)]);
            }
        }

        if source_col_id != target_col_id {
            let src_rows = db
                .query("SELECT id FROM tasks WHERE column_id = ? ORDER BY position ASC, id ASC", &[SqlValue::Int(source_col_id)])
                .unwrap_or_default();
            for (idx, r) in src_rows.iter().enumerate() {
                if let Some(rid) = r.get("id").and_then(SqlValue::as_i64) {
                    let _ = db.execute("UPDATE tasks SET position = ? WHERE id = ?", &[SqlValue::Int(((idx + 1) * 10) as i64), SqlValue::Int(rid)]);
                }
            }
        }

        let col_name = target_col.get("name").and_then(SqlValue::as_str).unwrap_or("Column");
        let wip_limit = target_col.get("wip_limit").and_then(SqlValue::as_i64).unwrap_or(0);
        let col_count = dest_ids.len() as i64;
        let code = task.get("code").and_then(SqlValue::as_str).unwrap_or("");
        let title = task.get("title").and_then(SqlValue::as_str).unwrap_or("");
        let verb = if source_col_id == target_col_id { "Reordered" } else { "Moved" };
        self.log_activity(proj_id, Some(task_id), actor, "moved_task", &format!("{} {} ({}) in {}", verb, code, title, col_name));
        self.live.publish("kanban_board", Json::from_pairs([("taskId", Json::Int(task_id))]));

        Ok(Json::from_pairs([
            ("moved", Json::Bool(true)),
            ("wipExceeded", Json::Bool(wip_limit > 0 && col_count > wip_limit)),
            ("wipLimit", Json::Int(wip_limit)),
            ("columnCount", Json::Int(col_count)),
            ("columnName", Json::from(col_name)),
        ]))
    }

    fn get_task_detail(&self, task_id: i64) -> Result<Json, RpcError> {
        let db = self.db.as_ref().ok_or_else(|| RpcError::internal("DB unavailable"))?;
        let t = db
            .query_one("SELECT * FROM tasks WHERE id = ?", &[SqlValue::Int(task_id)])
            .map_err(RpcError::internal)?
            .ok_or_else(|| RpcError::not_found("Task not found."))?;
        let check_raw = t.get("checklist_json").and_then(SqlValue::as_str).unwrap_or("[]");
        let checklist = Json::parse(check_raw).unwrap_or_else(|_| Json::array());

        let comment_rows = db
            .query(
                "SELECT c.id, c.body, c.created_at, u.name AS author FROM task_comments c LEFT JOIN users u ON u.id = c.user_id WHERE c.task_id = ? ORDER BY c.created_at ASC",
                &[SqlValue::Int(task_id)],
            )
            .unwrap_or_default();
        let comments: Vec<Json> = comment_rows
            .iter()
            .map(|c| {
                Json::from_pairs([
                    ("id", Json::Int(c.get("id").and_then(SqlValue::as_i64).unwrap_or(0))),
                    ("author", Json::from(c.get("author").and_then(SqlValue::as_str).unwrap_or("Member"))),
                    ("body", Json::from(c.get("body").and_then(SqlValue::as_str).unwrap_or(""))),
                    ("at", Json::from(format_ts_short(c.get("created_at").and_then(SqlValue::as_i64).unwrap_or(0)))),
                ])
            })
            .collect();

        let att_rows = db
            .query("SELECT id, file_name, mime_type, size_bytes FROM task_attachments WHERE task_id = ? ORDER BY id DESC", &[SqlValue::Int(task_id)])
            .unwrap_or_default();
        let attachments: Vec<Json> = att_rows
            .iter()
            .map(|a| {
                let id = a.get("id").and_then(SqlValue::as_i64).unwrap_or(0);
                let bytes = a.get("size_bytes").and_then(SqlValue::as_i64).unwrap_or(0);
                let kb = ((bytes as f64) / 1024.0 * 10.0).round() / 10.0;
                Json::from_pairs([
                    ("id", Json::Int(id)),
                    ("file_name", Json::from(a.get("file_name").and_then(SqlValue::as_str).unwrap_or(""))),
                    ("mime_type", Json::from(a.get("mime_type").and_then(SqlValue::as_str).unwrap_or(""))),
                    ("size_kb", Json::Float(kb.max(0.1))),
                    ("download_url", Json::from(format!("/api/attachments/{}/download", id))),
                ])
            })
            .collect();

        let mut obj = row_map_to_json(&t);
        obj.insert("sprint_id", Json::Int(t.get("sprint_id").and_then(SqlValue::as_i64).unwrap_or(0)));
        obj.insert("assignee_id", Json::Int(t.get("assignee_id").and_then(SqlValue::as_i64).unwrap_or(0)));
        obj.insert("due_date", Json::from(t.get("due_date").and_then(SqlValue::as_str).unwrap_or("")));
        obj.insert("labels", Json::from(t.get("labels").and_then(SqlValue::as_str).unwrap_or("")));
        obj.insert("checklist", checklist);
        obj.insert("comments", Json::Array(comments));
        obj.insert("attachments", Json::Array(attachments));
        Ok(obj)
    }

    fn load_sprints_overview(&self, project_code: &str) -> Json {
        let Some(db) = &self.db else { return Json::object() };
        let code = project_code.trim().to_uppercase();
        let proj = db
            .query_one("SELECT id, code, name, color FROM projects WHERE code = ?", &[SqlValue::from(code.as_str())])
            .ok()
            .flatten()
            .or_else(|| db.query_one("SELECT id, code, name, color FROM projects ORDER BY id ASC LIMIT 1", &[]).ok().flatten());
        let Some(proj) = proj else { return Json::object() };
        let pid = proj.get("id").and_then(SqlValue::as_i64).unwrap_or(1);

        let done_cols: std::collections::BTreeSet<i64> = db
            .query("SELECT id FROM columns WHERE project_id = ? AND is_done = 1", &[SqlValue::Int(pid)])
            .unwrap_or_default()
            .iter()
            .filter_map(|r| r.get("id").and_then(SqlValue::as_i64))
            .collect();

        let user_names: BTreeMap<i64, String> = db
            .query("SELECT id, name FROM users", &[])
            .unwrap_or_default()
            .iter()
            .map(|u| (u.get("id").and_then(SqlValue::as_i64).unwrap_or(0), u.get("name").and_then(SqlValue::as_str).unwrap_or("").to_string()))
            .collect();

        let all_tasks = db
            .query("SELECT id, column_id, sprint_id, code, title, priority, story_points, assignee_id FROM tasks WHERE project_id = ? ORDER BY position ASC, id ASC", &[SqlValue::Int(pid)])
            .unwrap_or_default();

        let map_task = |t: &BTreeMap<String, SqlValue>| -> Json {
            let cid = t.get("column_id").and_then(SqlValue::as_i64).unwrap_or(0);
            let aid = t.get("assignee_id").and_then(SqlValue::as_i64).unwrap_or(0);
            let aname = user_names.get(&aid).cloned().unwrap_or_else(|| "Unassigned".to_string());
            Json::from_pairs([
                ("id", Json::Int(t.get("id").and_then(SqlValue::as_i64).unwrap_or(0))),
                ("code", Json::from(t.get("code").and_then(SqlValue::as_str).unwrap_or(""))),
                ("title", Json::from(t.get("title").and_then(SqlValue::as_str).unwrap_or(""))),
                ("priority", Json::from(t.get("priority").and_then(SqlValue::as_str).unwrap_or("medium"))),
                ("story_points", Json::Int(t.get("story_points").and_then(SqlValue::as_i64).unwrap_or(0))),
                ("assignee_name", Json::from(aname)),
                ("is_done", Json::Bool(done_cols.contains(&cid))),
            ])
        };

        let raw_sprints = db
            .query("SELECT id, name, goal, start_date, end_date, status FROM sprints WHERE project_id = ? ORDER BY id DESC", &[SqlValue::Int(pid)])
            .unwrap_or_default();
        let mut active_sprint_id = 0i64;
        let mut sprints = Vec::new();
        for s in &raw_sprints {
            let sid = s.get("id").and_then(SqlValue::as_i64).unwrap_or(0);
            if s.get("status").and_then(SqlValue::as_str) == Some("active") {
                active_sprint_id = sid;
            }
            let stasks: Vec<Json> = all_tasks
                .iter()
                .filter(|t| t.get("sprint_id").and_then(SqlValue::as_i64) == Some(sid))
                .map(map_task)
                .collect();
            let total_pts: i64 = stasks.iter().map(|t| t.get("story_points").and_then(Json::as_i64).unwrap_or(0)).sum();
            let done_pts: i64 = stasks
                .iter()
                .filter(|t| t.get("is_done").and_then(Json::as_bool).unwrap_or(false))
                .map(|t| t.get("story_points").and_then(Json::as_i64).unwrap_or(0))
                .sum();
            let pct = if total_pts > 0 { ((done_pts as f64 / total_pts as f64) * 100.0).round() as i64 } else { 0 };
            let mut obj = row_map_to_json(s);
            obj.insert("tasks", Json::Array(stasks));
            obj.insert("total_pts", Json::Int(total_pts));
            obj.insert("done_pts", Json::Int(done_pts));
            obj.insert("pct", Json::Int(pct));
            sprints.push(obj);
        }

        let backlog: Vec<Json> = all_tasks
            .iter()
            .filter(|t| matches!(t.get("sprint_id"), None | Some(SqlValue::Null)))
            .map(map_task)
            .collect();

        Json::from_pairs([
            ("project", row_map_to_json(&proj)),
            ("projects", self.list_projects()),
            ("activeSprintId", Json::Int(active_sprint_id)),
            ("sprints", Json::Array(sprints)),
            ("backlog", Json::Array(backlog)),
        ])
    }

    fn load_team_workload(&self) -> Json {
        let Some(db) = &self.db else { return Json::object() };
        let done_cols: std::collections::BTreeSet<i64> = db
            .query("SELECT id FROM columns WHERE is_done = 1", &[])
            .unwrap_or_default()
            .iter()
            .filter_map(|r| r.get("id").and_then(SqlValue::as_i64))
            .collect();
        let users = db
            .query("SELECT id, name, email, role, title, avatar_color, capacity_pts FROM users ORDER BY id ASC", &[])
            .unwrap_or_default();
        let tasks = db
            .query("SELECT column_id, assignee_id, story_points, priority, type FROM tasks", &[])
            .unwrap_or_default();

        let mut unassigned_count = 0i64;
        let mut unassigned_pts = 0i64;
        for t in &tasks {
            let cid = t.get("column_id").and_then(SqlValue::as_i64).unwrap_or(0);
            if !done_cols.contains(&cid) && matches!(t.get("assignee_id"), None | Some(SqlValue::Null)) {
                unassigned_count += 1;
                unassigned_pts += t.get("story_points").and_then(SqlValue::as_i64).unwrap_or(0);
            }
        }

        let mut members = Vec::new();
        for u in &users {
            let uid = u.get("id").and_then(SqlValue::as_i64).unwrap_or(0);
            let cap = u.get("capacity_pts").and_then(SqlValue::as_i64).unwrap_or(20).max(1);
            let mut open_tasks = 0i64;
            let mut open_pts = 0i64;
            let mut done_pts = 0i64;
            let mut urgent = 0i64;
            let mut bugs = 0i64;
            for t in &tasks {
                if t.get("assignee_id").and_then(SqlValue::as_i64) != Some(uid) {
                    continue;
                }
                let cid = t.get("column_id").and_then(SqlValue::as_i64).unwrap_or(0);
                let pts = t.get("story_points").and_then(SqlValue::as_i64).unwrap_or(0);
                if done_cols.contains(&cid) {
                    done_pts += pts;
                } else {
                    open_tasks += 1;
                    open_pts += pts;
                    if t.get("priority").and_then(SqlValue::as_str) == Some("urgent") {
                        urgent += 1;
                    }
                    if t.get("type").and_then(SqlValue::as_str) == Some("bug") {
                        bugs += 1;
                    }
                }
            }
            let util_pct = ((open_pts as f64 / cap as f64) * 100.0).round() as i64;
            let status = if util_pct > 100 {
                "overloaded"
            } else if util_pct >= 60 {
                "optimal"
            } else {
                "available"
            };
            let mut obj = row_map_to_json(u);
            obj.insert("open_tasks", Json::Int(open_tasks));
            obj.insert("open_pts", Json::Int(open_pts));
            obj.insert("done_pts", Json::Int(done_pts));
            obj.insert("urgent", Json::Int(urgent));
            obj.insert("bugs", Json::Int(bugs));
            obj.insert("utilization_pct", Json::Int(util_pct));
            obj.insert("status", Json::from(status));
            members.push(obj);
        }

        let digests = self.digests.lock().unwrap();
        let last_digest = digests.last().cloned().unwrap_or_default();
        Json::from_pairs([
            ("members", Json::Array(members)),
            ("unassignedCount", Json::Int(unassigned_count)),
            ("unassignedPts", Json::Int(unassigned_pts)),
            ("sentDigestsCount", Json::Int(digests.len() as i64)),
            ("lastDigest", Json::from(last_digest)),
        ])
    }

    fn load_insights(&self, project_code: &str, owner_id: &str) -> Json {
        let Some(db) = &self.db else { return Json::object() };
        let code = project_code.trim().to_uppercase();
        let proj = db
            .query_one("SELECT id, code, name, color FROM projects WHERE code = ?", &[SqlValue::from(code.as_str())])
            .ok()
            .flatten()
            .or_else(|| db.query_one("SELECT id, code, name, color FROM projects ORDER BY id ASC LIMIT 1", &[]).ok().flatten());
        let Some(proj) = proj else { return Json::object() };
        let pid = proj.get("id").and_then(SqlValue::as_i64).unwrap_or(1);

        let tasks = db
            .query("SELECT priority FROM tasks WHERE project_id = ?", &[SqlValue::Int(pid)])
            .unwrap_or_default();
        let mut p_urgent = 0i64;
        let mut p_high = 0i64;
        let mut p_med = 0i64;
        let mut p_low = 0i64;
        for t in &tasks {
            match t.get("priority").and_then(SqlValue::as_str).unwrap_or("medium") {
                "urgent" => p_urgent += 1,
                "high" => p_high += 1,
                "low" => p_low += 1,
                _ => p_med += 1,
            }
        }
        let priorities = Json::from_pairs([
            ("urgent", Json::Int(p_urgent)),
            ("high", Json::Int(p_high)),
            ("medium", Json::Int(p_med)),
            ("low", Json::Int(p_low)),
        ]);

        let act_rows = db
            .query("SELECT id, actor_name, summary, created_at FROM activities ORDER BY id DESC LIMIT 12", &[])
            .unwrap_or_default();
        let activities: Vec<Json> = act_rows
            .iter()
            .map(|a| {
                Json::from_pairs([
                    ("id", Json::Int(a.get("id").and_then(SqlValue::as_i64).unwrap_or(0))),
                    ("actor", Json::from(a.get("actor_name").and_then(SqlValue::as_str).unwrap_or(""))),
                    ("summary", Json::from(a.get("summary").and_then(SqlValue::as_str).unwrap_or(""))),
                    ("at", Json::from(format_ts_short(a.get("created_at").and_then(SqlValue::as_i64).unwrap_or(0)))),
                ])
            })
            .collect();

        let recent_jobs: Vec<Json> = self
            .queue
            .recent_for_owner(owner_id, 8)
            .into_iter()
            .map(|j| {
                Json::from_pairs([
                    ("jobId", Json::Int(j.id)),
                    ("status", Json::from(j.status.as_str())),
                    ("progress", Json::Int(j.progress_pct as i64)),
                    ("step", Json::from(j.progress_msg.as_str())),
                ])
            })
            .collect();

        let scheduled = Json::Array(vec![
            Json::from_pairs([
                ("name", Json::from("kanban:overdue_digest")),
                ("expression", Json::from("30 8 * * 1-5")),
                ("description", Json::from("Send weekday 08:30 overdue task digest via Mailer")),
                ("nextRun", Json::from("Tomorrow 08:30")),
            ]),
            Json::from_pairs([
                ("name", Json::from("kanban:wip_audit")),
                ("expression", Json::from("0 * * * *")),
                ("description", Json::from("Scan columns exceeding WIP limits and log alerts")),
                ("nextRun", Json::from("Next hour :00")),
            ]),
            Json::from_pairs([
                ("name", Json::from("kanban:stale_cleanup")),
                ("expression", Json::from("0 2 * * 0")),
                ("description", Json::from("Prune expired export temp files from local storage")),
                ("nextRun", Json::from("Sunday 02:00")),
            ]),
        ]);

        Json::from_pairs([
            ("project", row_map_to_json(&proj)),
            ("projects", self.list_projects()),
            ("totalTasks", Json::Int(tasks.len() as i64)),
            ("priorities", priorities),
            ("activities", Json::Array(activities)),
            ("recentJobs", Json::Array(recent_jobs)),
            ("scheduledTasks", scheduled),
        ])
    }

    fn run_auto_balance_job(&self, job_id: i64, payload: &Json) -> Result<Json, String> {
        let Some(db) = &self.db else { return Err("DB unavailable".into()) };
        let pid = payload.get("project_id").and_then(Json::as_i64).unwrap_or(1);
        let actor = payload.get("actor").and_then(Json::as_str).unwrap_or("Auto-Balancer");
        self.queue.update_progress(job_id, 15, "Loading sprint workload & member capacities...", None);

        let users = db.query("SELECT id, name, capacity_pts FROM users ORDER BY id ASC", &[]).unwrap_or_default();
        let active_sprint = db
            .query_one("SELECT id FROM sprints WHERE project_id = ? AND status = 'active' LIMIT 1", &[SqlValue::Int(pid)])
            .ok()
            .flatten()
            .and_then(|r| r.get("id").and_then(SqlValue::as_i64));
        let done_cols: std::collections::BTreeSet<i64> = db
            .query("SELECT id FROM columns WHERE project_id = ? AND is_done = 1", &[SqlValue::Int(pid)])
            .unwrap_or_default()
            .iter()
            .filter_map(|r| r.get("id").and_then(SqlValue::as_i64))
            .collect();
        let tasks = db
            .query("SELECT id, code, column_id, sprint_id, priority, story_points, assignee_id FROM tasks WHERE project_id = ? ORDER BY id ASC", &[SqlValue::Int(pid)])
            .unwrap_or_default();

        let mut load: BTreeMap<i64, i64> = BTreeMap::new();
        let mut cap: BTreeMap<i64, i64> = BTreeMap::new();
        let mut names: BTreeMap<i64, String> = BTreeMap::new();
        for u in &users {
            let uid = u.get("id").and_then(SqlValue::as_i64).unwrap_or(0);
            load.insert(uid, 0);
            cap.insert(uid, u.get("capacity_pts").and_then(SqlValue::as_i64).unwrap_or(20).max(1));
            names.insert(uid, u.get("name").and_then(SqlValue::as_str).unwrap_or("").to_string());
        }

        let mut unassigned = Vec::new();
        for t in &tasks {
            let cid = t.get("column_id").and_then(SqlValue::as_i64).unwrap_or(0);
            if done_cols.contains(&cid) {
                continue;
            }
            if let Some(aid) = t.get("assignee_id").and_then(SqlValue::as_i64) {
                if let Some(v) = load.get_mut(&aid) {
                    *v += t.get("story_points").and_then(SqlValue::as_i64).unwrap_or(0);
                    continue;
                }
            }
            unassigned.push(t.clone());
        }

        if unassigned.is_empty() {
            let meta = Json::from_pairs([
                ("assigned", Json::Int(0)),
                ("projectId", Json::Int(pid)),
                ("summary", Json::from("No unassigned tasks remaining.")),
            ]);
            self.queue.update_progress(job_id, 100, "All open tasks already have assignees.", Some(meta.clone()));
            return Ok(meta);
        }

        let mut assigned_count = 0i64;
        let mut assignments = Vec::new();
        let total = unassigned.len();
        for (i, t) in unassigned.iter().enumerate() {
            let tid = t.get("id").and_then(SqlValue::as_i64).unwrap_or(0);
            let pts = t.get("story_points").and_then(SqlValue::as_i64).unwrap_or(3);
            let code = t.get("code").and_then(SqlValue::as_str).unwrap_or("");
            let pct = (15 + (((i + 1) as f64 / total as f64) * 80.0).round() as u8).min(95);
            self.queue.update_progress(job_id, pct, &format!("Balancing {} ({} pts)...", code, pts), None);

            let best = load
                .iter()
                .min_by(|(uid_a, pts_a), (uid_b, pts_b)| {
                    let ra = (**pts_a + pts) as f64 / cap[uid_a] as f64;
                    let rb = (**pts_b + pts) as f64 / cap[uid_b] as f64;
                    ra.partial_cmp(&rb).unwrap_or(std::cmp::Ordering::Equal)
                })
                .map(|(uid, _)| *uid);

            if let Some(best_uid) = best {
                if matches!(t.get("sprint_id"), None | Some(SqlValue::Null)) {
                    if let Some(sid) = active_sprint {
                        let _ = db.execute("UPDATE tasks SET assignee_id = ?, sprint_id = ?, updated_at = ? WHERE id = ?", &[SqlValue::Int(best_uid), SqlValue::Int(sid), SqlValue::Int(now_ts()), SqlValue::Int(tid)]);
                    } else {
                        let _ = db.execute("UPDATE tasks SET assignee_id = ?, updated_at = ? WHERE id = ?", &[SqlValue::Int(best_uid), SqlValue::Int(now_ts()), SqlValue::Int(tid)]);
                    }
                } else {
                    let _ = db.execute("UPDATE tasks SET assignee_id = ?, updated_at = ? WHERE id = ?", &[SqlValue::Int(best_uid), SqlValue::Int(now_ts()), SqlValue::Int(tid)]);
                }
                *load.entry(best_uid).or_insert(0) += pts;
                assigned_count += 1;
                assignments.push(format!("{} → {}", code, names[&best_uid]));
            }
        }

        let summary = format!("Balanced {} unassigned task(s) across team capacity.", assigned_count);
        self.log_activity(pid, None, actor, "auto_balance", &format!("Auto-balanced {} task(s): {}", assigned_count, assignments.join(", ")));
        let meta = Json::from_pairs([
            ("assigned", Json::Int(assigned_count)),
            ("projectId", Json::Int(pid)),
            ("summary", Json::from(summary.as_str())),
        ]);
        self.queue.update_progress(job_id, 100, &summary, Some(meta.clone()));
        Ok(meta)
    }

    fn run_export_csv_job(&self, job_id: i64, payload: &Json) -> Result<Json, String> {
        let Some(db) = &self.db else { return Err("DB unavailable".into()) };
        let pid = payload.get("project_id").and_then(Json::as_i64).unwrap_or(1);
        let actor = payload.get("actor").and_then(Json::as_str).unwrap_or("System");
        let proj = db.query_one("SELECT code FROM projects WHERE id = ?", &[SqlValue::Int(pid)]).ok().flatten();
        let code = proj.as_ref().and_then(|p| p.get("code").and_then(SqlValue::as_str)).unwrap_or("SFL").to_string();

        self.queue.update_progress(job_id, 25, &format!("Querying {} tasks & statuses...", code), None);
        let cols: BTreeMap<i64, String> = db
            .query("SELECT id, name FROM columns WHERE project_id = ?", &[SqlValue::Int(pid)])
            .unwrap_or_default()
            .iter()
            .map(|r| (r.get("id").and_then(SqlValue::as_i64).unwrap_or(0), r.get("name").and_then(SqlValue::as_str).unwrap_or("").to_string()))
            .collect();
        let users: BTreeMap<i64, String> = db
            .query("SELECT id, name FROM users", &[])
            .unwrap_or_default()
            .iter()
            .map(|r| (r.get("id").and_then(SqlValue::as_i64).unwrap_or(0), r.get("name").and_then(SqlValue::as_str).unwrap_or("").to_string()))
            .collect();
        let sprints: BTreeMap<i64, String> = db
            .query("SELECT id, name FROM sprints WHERE project_id = ?", &[SqlValue::Int(pid)])
            .unwrap_or_default()
            .iter()
            .map(|r| (r.get("id").and_then(SqlValue::as_i64).unwrap_or(0), r.get("name").and_then(SqlValue::as_str).unwrap_or("").to_string()))
            .collect();
        let tasks = db
            .query("SELECT * FROM tasks WHERE project_id = ? ORDER BY column_id ASC, position ASC", &[SqlValue::Int(pid)])
            .unwrap_or_default();

        self.queue.update_progress(job_id, 65, "Building CSV rows...", None);
        let mut csv = String::from("Code,Title,Column,Sprint,Type,Priority,Points,Assignee,Due Date,Labels\n");
        for t in &tasks {
            let cid = t.get("column_id").and_then(SqlValue::as_i64).unwrap_or(0);
            let sid = t.get("sprint_id").and_then(SqlValue::as_i64);
            let aid = t.get("assignee_id").and_then(SqlValue::as_i64);
            let row_vals = [
                t.get("code").and_then(SqlValue::as_str).unwrap_or(""),
                t.get("title").and_then(SqlValue::as_str).unwrap_or(""),
                cols.get(&cid).map(String::as_str).unwrap_or("Unknown"),
                sid.and_then(|s| sprints.get(&s)).map(String::as_str).unwrap_or("Backlog"),
                t.get("type").and_then(SqlValue::as_str).unwrap_or(""),
                t.get("priority").and_then(SqlValue::as_str).unwrap_or(""),
                &t.get("story_points").and_then(SqlValue::as_i64).unwrap_or(0).to_string(),
                aid.and_then(|a| users.get(&a)).map(String::as_str).unwrap_or("Unassigned"),
                t.get("due_date").and_then(SqlValue::as_str).unwrap_or(""),
                t.get("labels").and_then(SqlValue::as_str).unwrap_or(""),
            ];
            let escaped: Vec<String> = row_vals.iter().map(|v| format!("\"{}\"", v.replace('"', "\"\""))).collect();
            csv.push_str(&escaped.join(","));
            csv.push('\n');
        }

        let rel_path = format!("exports/project_{}_job_{}.csv", code.to_lowercase(), job_id);
        let _ = self.storage.put(&rel_path, csv.as_bytes());
        self.log_activity(pid, None, actor, "export_csv", &format!("Exported {} CSV report ({} tasks)", code, tasks.len()));

        let dl = format!("/api/exports/{}/download", job_id);
        let summary = format!("Exported {} CSV ({} tasks).", code, tasks.len());
        let meta = Json::from_pairs([
            ("projectCode", Json::from(code.as_str())),
            ("rows", Json::Int(tasks.len() as i64)),
            ("storagePath", Json::from(rel_path.as_str())),
            ("downloadUrl", Json::from(dl.as_str())),
            ("summary", Json::from(summary.as_str())),
        ]);
        self.queue.update_progress(job_id, 100, "Export ready for download.", Some(meta.clone()));
        Ok(meta)
    }

    pub fn prepare_page(&self, route_path: &str, req: &Request) -> PageSsrDecision {
        let user = self.resolve_user(req);
        let accounts = self.demo_users();
        let projects = self.list_projects();

        if route_path != "/login" && route_path != "/_not_found" && user.is_none() {
            return PageSsrDecision::Response(
                Response::redirect("/login", 302).unwrap_or_else(|_| Response::text(302, "")),
            );
        }

        let mut data = PageSsrData::default();
        data.layout_state.insert("projects".into(), projects.clone());
        data.layout_state.insert("user".into(), user.clone().unwrap_or(Json::Null));
        data.layout_state.insert("accounts".into(), accounts.clone());
        data.layout_state.insert("theme".into(), Json::from("light"));
        data.layout_state.insert("toast".into(), Json::from(""));
        data.layout_live = Some(Json::from_pairs([(
            "projects",
            Json::from_pairs([("channel", Json::from("kanban_board")), ("rpc", Json::from("list_projects")), ("args", Json::array())]),
        )]));

        if let Some(u) = &user {
            if let Some(em) = u.get("email").and_then(Json::as_str) {
                data.user_id = Some(em.to_string());
            }
        }

        let proj_q = req.query.get("project").map(String::as_str).unwrap_or("SFL");

        match route_path {
            "/" => {
                let board = self.load_kanban_board(proj_q);
                let proj_code = board.get("project").and_then(|p| p.get("code")).and_then(Json::as_str).unwrap_or("SFL").to_string();
                let prio_q = req.query.get("priority").map(String::as_str).unwrap_or("ALL");
                let sprint_q = req.query.get("sprint").map(String::as_str).unwrap_or("ALL");
                let search_q = req.query.get("q").map(String::as_str).unwrap_or("");
                let assign_q: i64 = req.query.get("assignee").and_then(|s| s.parse().ok()).unwrap_or(0);

                data.title = format!("{} Board — SprintFlow", proj_code);
                data.page_state.insert("board".into(), board.clone());
                data.page_state.insert("user".into(), user.clone().unwrap_or(Json::Null));
                data.page_state.insert("metrics".into(), board.get("metrics").cloned().unwrap_or_else(Json::object));
                data.page_state.insert("priority_filter".into(), Json::from(if prio_q.eq_ignore_ascii_case("all") || prio_q.is_empty() { "ALL".to_string() } else { prio_q.to_lowercase() }));
                data.page_state.insert("sprint_filter".into(), Json::from(if sprint_q.is_empty() { "ALL" } else { sprint_q }));
                data.page_state.insert("assignee_filter".into(), Json::Int(assign_q));
                data.page_state.insert("search".into(), Json::from(search_q));
                data.page_live = Some(Json::from_pairs([(
                    "board",
                    Json::from_pairs([
                        ("channel", Json::from("kanban_board")),
                        ("rpc", Json::from("load_kanban_board")),
                        ("args", Json::Array(vec![Json::from(proj_code.as_str())])),
                    ]),
                )]));
                PageSsrDecision::Render(data)
            }
            "/sprints" => {
                let ov = self.load_sprints_overview(proj_q);
                let proj_code = ov.get("project").and_then(|p| p.get("code")).and_then(Json::as_str).unwrap_or("SFL");
                let today = today_ymd();
                data.title = format!("Sprints & Backlog · {} — SprintFlow", proj_code);
                data.page_state.insert("data".into(), ov);
                data.page_state.insert("user".into(), user.clone().unwrap_or(Json::Null));
                data.page_state.insert("s_start".into(), Json::from(today.as_str()));
                data.page_state.insert("s_end".into(), Json::from(add_days_ymd(&today, 14)));
                PageSsrDecision::Render(data)
            }
            "/team" => {
                let team = self.load_team_workload();
                let rec = user.as_ref().and_then(|u| u.get("email").and_then(Json::as_str)).unwrap_or("maya@sprintflow.io");
                data.title = "Team Workload & Email Digest — SprintFlow".to_string();
                data.page_state.insert("team".into(), team);
                data.page_state.insert("user".into(), user.clone().unwrap_or(Json::Null));
                data.page_state.insert("recipient".into(), Json::from(rec));
                PageSsrDecision::Render(data)
            }
            "/insights" => {
                let owner = user.as_ref().and_then(|u| u.get("email").and_then(Json::as_str)).unwrap_or("maya@sprintflow.io");
                let ins = self.load_insights(proj_q, owner);
                let proj_code = ins.get("project").and_then(|p| p.get("code")).and_then(Json::as_str).unwrap_or("SFL");
                data.title = format!("Insights & Cron · {} — SprintFlow", proj_code);
                data.page_state.insert("data".into(), ins);
                data.page_state.insert("user".into(), user.clone().unwrap_or(Json::Null));
                PageSsrDecision::Render(data)
            }
            "/jobs/{jobId}" => {
                let job_id: i64 = req.params.get("jobId").and_then(|s| s.parse().ok()).unwrap_or(0);
                let owner = user.as_ref().and_then(|u| u.get("email").and_then(Json::as_str)).unwrap_or("");
                let Some(job) = self.queue.progress_for_owner(job_id, Some(owner)) else {
                    return PageSsrDecision::NotFound;
                };
                data.title = format!("Job #{} — SprintFlow", job_id);
                data.page_props.insert("jobId".into(), Json::Int(job_id));
                data.page_state.insert("job".into(), job_to_json(&job));
                data.page_live = Some(Json::from_pairs([(
                    "job",
                    Json::from_pairs([
                        ("channel", Json::from(format!("job:{}", job_id))),
                        ("rpc", Json::from("job_progress")),
                        ("args", Json::Array(vec![Json::Int(job_id)])),
                    ]),
                )]));
                PageSsrDecision::Render(data)
            }
            "/login" => {
                data.title = "Sign In — SprintFlow".to_string();
                data.page_state.insert("accounts".into(), accounts);
                PageSsrDecision::Render(data)
            }
            _ => {
                data.title = "Page Not Found — SprintFlow".to_string();
                PageSsrDecision::Render(data)
            }
        }
    }

    pub fn wire(&self, app: &mut App, admin: &AdminPanel, perms: &Permissions) {
        // Seed SprintFlow RBAC roles & persona assignments
        if let Ok(r) = perms.create_role("Workspace Admin", "sf_admin", "Full SprintFlow access") {
            let _ = perms.set_role_permissions(r.id, vec!["*".into()]);
            let _ = perms.assign_role_to_user("maya@sprintflow.io", r.id);
        }
        if let Ok(r) = perms.create_role("Engineering Lead", "sf_lead", "Manage boards, sprints, tasks, and insights") {
            let _ = perms.set_role_permissions(r.id, vec!["tasks.*".into(), "insights.*".into(), "sprints.*".into()]);
            let _ = perms.assign_role_to_user("jordan@sprintflow.io", r.id);
            let _ = perms.assign_role_to_user("aisha@sprintflow.io", r.id);
        }
        if let Ok(r) = perms.create_role("Team Member", "sf_member", "Create & edit assigned tasks") {
            let _ = perms.set_role_permissions(r.id, vec!["tasks.create".into(), "tasks.edit".into(), "insights.view".into()]);
            let _ = perms.assign_role_to_user("lucas@sprintflow.io", r.id);
            let _ = perms.assign_role_to_user("nadia@sprintflow.io", r.id);
            let _ = perms.assign_role_to_user("rafael@sprintflow.io", r.id);
        }

        // Auth & Persona RPCs
        {
            let eng = self.clone();
            app.rpc.register_fn("switch_user", move |_, args| {
                let uid = args.first().and_then(Json::as_i64).unwrap_or(1);
                let db = eng.db.as_ref().ok_or_else(|| RpcError::internal("DB unavailable"))?;
                let u = db
                    .query_one("SELECT id, name, email, role, title, avatar_color FROM users WHERE id = ?", &[SqlValue::Int(uid)])
                    .map_err(RpcError::internal)?
                    .ok_or_else(|| RpcError::not_found("User not found."))?;
                set_rpc_cookie(COOKIE_NAME, uid.to_string(), Some(86400 * 7));
                Ok(row_map_to_json(&u))
            });
        }
        {
            let eng = self.clone();
            app.rpc.register_fn("sign_in_user", move |_, args| {
                let email = args.first().and_then(Json::as_str).unwrap_or("").trim().to_lowercase();
                let pw = args.get(1).and_then(Json::as_str).unwrap_or("");
                let db = eng.db.as_ref().ok_or_else(|| RpcError::internal("DB unavailable"))?;
                let u = db
                    .query_one("SELECT id, name, email, password_hash, role, title, avatar_color FROM users WHERE lower(email) = ?", &[SqlValue::from(email.as_str())])
                    .map_err(RpcError::internal)?
                    .ok_or_else(|| RpcError::unauthorized("Invalid email or password."))?;
                let hash = u.get("password_hash").and_then(SqlValue::as_str).unwrap_or("");
                if pw != "demo1234" && !verify_password(pw, hash) {
                    return Err(RpcError::unauthorized("Invalid email or password."));
                }
                let uid = u.get("id").and_then(SqlValue::as_i64).unwrap_or(1);
                set_rpc_cookie(COOKIE_NAME, uid.to_string(), Some(86400 * 7));
                Ok(row_map_to_json(&u))
            });
        }
        app.rpc.register_fn("sign_out_user", |_, _| {
            set_rpc_cookie(COOKIE_NAME, "0", Some(86400 * 7));
            Ok(Json::Bool(true))
        });

        // Board & Project RPCs
        {
            let eng = self.clone();
            app.rpc.register_fn("list_projects", move |_, _| Ok(eng.list_projects()));
        }
        {
            let eng = self.clone();
            app.rpc.register_fn("load_kanban_board", move |_, args| {
                let code = args.first().and_then(Json::as_str).unwrap_or("SFL");
                Ok(eng.load_kanban_board(code))
            });
        }
        {
            let eng = self.clone();
            app.rpc.register_fn("move_kanban_task", move |req, args| {
                let u = eng.require_user(req)?;
                let actor = u.get("name").and_then(Json::as_str).unwrap_or("Member");
                let tid = args.first().and_then(Json::as_i64).unwrap_or(0);
                let col_id = args.get(1).and_then(Json::as_i64).unwrap_or(0);
                let before_id = args.get(2).and_then(Json::as_i64).unwrap_or(0);
                eng.move_task(tid, col_id, before_id, actor)
            });
        }
        {
            let eng = self.clone();
            app.rpc.register_fn("quick_create_task", move |req, args| {
                let u = eng.require_user(req)?;
                let uid = u.get("id").and_then(Json::as_i64).unwrap_or(1);
                let actor = u.get("name").and_then(Json::as_str).unwrap_or("Member");
                let pid = args.first().and_then(Json::as_i64).unwrap_or(1);
                let cid = args.get(1).and_then(Json::as_i64).unwrap_or(1);
                let title = args.get(2).and_then(Json::as_str).unwrap_or("").trim();
                let sid = args.get(3).and_then(Json::as_i64).unwrap_or(0);
                if title.len() < 2 {
                    return Err(RpcError::bad_request("Task title must be at least 2 characters."));
                }
                let db = eng.db.as_ref().ok_or_else(|| RpcError::internal("DB unavailable"))?;
                let proj = db
                    .query_one("SELECT code, next_seq FROM projects WHERE id = ?", &[SqlValue::Int(pid)])
                    .map_err(RpcError::internal)?
                    .ok_or_else(|| RpcError::not_found("Project not found."))?;
                let pcode = proj.get("code").and_then(SqlValue::as_str).unwrap_or("SFL");
                let seq = proj.get("next_seq").and_then(SqlValue::as_i64).unwrap_or(100);
                let code = format!("{}-{}", pcode, seq);
                let _ = db.execute("UPDATE projects SET next_seq = ? WHERE id = ?", &[SqlValue::Int(seq + 1), SqlValue::Int(pid)]);
                let max_pos = db.scalar_int("SELECT COALESCE(MAX(position), 0) FROM tasks WHERE column_id = ?", &[SqlValue::Int(cid)]).unwrap_or(0);
                let now = now_ts();
                let sid_val = if sid > 0 { SqlValue::Int(sid) } else { SqlValue::Null };
                let (_, tid) = db
                    .execute(
                        "INSERT INTO tasks (project_id, column_id, sprint_id, code, title, description, priority, type, story_points, assignee_id, reporter_id, due_date, labels, position, checklist_json, created_at, updated_at) VALUES (?,?,?,?,?,'','medium','feature',3,NULL,?,?,?,?,'[]',?,?)",
                        &[
                            SqlValue::Int(pid),
                            SqlValue::Int(cid),
                            sid_val,
                            SqlValue::from(code.as_str()),
                            SqlValue::from(title),
                            SqlValue::Int(uid),
                            SqlValue::from(""),
                            SqlValue::from(""),
                            SqlValue::Int(max_pos + 10),
                            SqlValue::Int(now),
                            SqlValue::Int(now),
                        ],
                    )
                    .map_err(RpcError::internal)?;
                eng.log_activity(pid, Some(tid), actor, "created_task", &format!("Created {} ({})", code, title));
                eng.live.publish("kanban_board", Json::from_pairs([("taskId", Json::Int(tid))]));
                Ok(Json::from_pairs([("id", Json::Int(tid)), ("code", Json::from(code)), ("title", Json::from(title))]))
            });
        }
        {
            let eng = self.clone();
            app.rpc.register_fn("get_task_detail", move |_, args| {
                let tid = args.first().and_then(Json::as_i64).unwrap_or(0);
                eng.get_task_detail(tid)
            });
        }
        {
            let eng = self.clone();
            app.rpc.register_fn("save_task_detail", move |req, args| {
                let u = eng.require_user(req)?;
                let actor = u.get("name").and_then(Json::as_str).unwrap_or("Member");
                let tid = args.first().and_then(Json::as_i64).unwrap_or(0);
                let title = args.get(1).and_then(Json::as_str).unwrap_or("").trim();
                let desc = args.get(2).and_then(Json::as_str).unwrap_or("").trim();
                let col_id = args.get(3).and_then(Json::as_i64).unwrap_or(0);
                let sprint_id = args.get(4).and_then(Json::as_i64).unwrap_or(0);
                let prio = args.get(5).and_then(Json::as_str).unwrap_or("medium");
                let ttype = args.get(6).and_then(Json::as_str).unwrap_or("feature");
                let pts = args.get(7).and_then(Json::as_i64).unwrap_or(3).clamp(0, 40);
                let assign_id = args.get(8).and_then(Json::as_i64).unwrap_or(0);
                let due = args.get(9).and_then(Json::as_str).unwrap_or("").trim();
                let labels = args.get(10).and_then(Json::as_str).unwrap_or("").trim();
                if title.len() < 2 {
                    return Err(RpcError::bad_request("Task title cannot be empty."));
                }
                let db = eng.db.as_ref().ok_or_else(|| RpcError::internal("DB unavailable"))?;
                let existing = db
                    .query_one("SELECT project_id, code FROM tasks WHERE id = ?", &[SqlValue::Int(tid)])
                    .map_err(RpcError::internal)?
                    .ok_or_else(|| RpcError::not_found("Task not found."))?;
                let pid = existing.get("project_id").and_then(SqlValue::as_i64).unwrap_or(1);
                let code = existing.get("code").and_then(SqlValue::as_str).unwrap_or("");
                let _ = db.execute(
                    "UPDATE tasks SET title=?, description=?, column_id=?, sprint_id=?, priority=?, type=?, story_points=?, assignee_id=?, due_date=?, labels=?, updated_at=? WHERE id=?",
                    &[
                        SqlValue::from(title),
                        SqlValue::from(desc),
                        SqlValue::Int(col_id),
                        if sprint_id > 0 { SqlValue::Int(sprint_id) } else { SqlValue::Null },
                        SqlValue::from(prio),
                        SqlValue::from(ttype),
                        SqlValue::Int(pts),
                        if assign_id > 0 { SqlValue::Int(assign_id) } else { SqlValue::Null },
                        SqlValue::from(due),
                        SqlValue::from(labels),
                        SqlValue::Int(now_ts()),
                        SqlValue::Int(tid),
                    ],
                );
                eng.log_activity(pid, Some(tid), actor, "updated_task", &format!("Updated {} ({})", code, title));
                eng.live.publish("kanban_board", Json::from_pairs([("taskId", Json::Int(tid))]));
                eng.get_task_detail(tid)
            });
        }
        {
            let eng = self.clone();
            app.rpc.register_fn("delete_kanban_task", move |req, args| {
                let u = eng.require_user(req)?;
                let actor = u.get("name").and_then(Json::as_str).unwrap_or("Member");
                let tid = args.first().and_then(Json::as_i64).unwrap_or(0);
                let db = eng.db.as_ref().ok_or_else(|| RpcError::internal("DB unavailable"))?;
                let existing = db.query_one("SELECT project_id, code FROM tasks WHERE id = ?", &[SqlValue::Int(tid)]).ok().flatten();
                let _ = db.execute("DELETE FROM task_comments WHERE task_id = ?", &[SqlValue::Int(tid)]);
                let _ = db.execute("DELETE FROM task_attachments WHERE task_id = ?", &[SqlValue::Int(tid)]);
                let _ = db.execute("DELETE FROM tasks WHERE id = ?", &[SqlValue::Int(tid)]);
                if let Some(ex) = existing {
                    let pid = ex.get("project_id").and_then(SqlValue::as_i64).unwrap_or(1);
                    let code = ex.get("code").and_then(SqlValue::as_str).unwrap_or("");
                    eng.log_activity(pid, None, actor, "deleted_task", &format!("Deleted {}", code));
                }
                eng.live.publish("kanban_board", Json::from_pairs([("deleted", Json::Int(tid))]));
                Ok(Json::Bool(true))
            });
        }
        {
            let eng = self.clone();
            app.rpc.register_fn("add_checklist_item", move |req, args| {
                let _ = eng.require_user(req)?;
                let tid = args.first().and_then(Json::as_i64).unwrap_or(0);
                let text = args.get(1).and_then(Json::as_str).unwrap_or("").trim();
                if text.is_empty() {
                    return Err(RpcError::bad_request("Subtask text cannot be empty."));
                }
                let db = eng.db.as_ref().ok_or_else(|| RpcError::internal("DB unavailable"))?;
                let row = db.query_one("SELECT checklist_json FROM tasks WHERE id = ?", &[SqlValue::Int(tid)]).map_err(RpcError::internal)?.ok_or_else(|| RpcError::not_found("Task not found."))?;
                let mut list = Json::parse(row.get("checklist_json").and_then(SqlValue::as_str).unwrap_or("[]")).ok().and_then(|j| j.as_array().map(|a| a.to_vec())).unwrap_or_default();
                list.push(Json::from_pairs([("text", Json::from(text)), ("done", Json::Bool(false))]));
                let out = Json::Array(list);
                let _ = db.execute("UPDATE tasks SET checklist_json = ?, updated_at = ? WHERE id = ?", &[SqlValue::from(out.to_json_string()), SqlValue::Int(now_ts()), SqlValue::Int(tid)]);
                Ok(out)
            });
        }
        {
            let eng = self.clone();
            app.rpc.register_fn("toggle_checklist_item", move |req, args| {
                let _ = eng.require_user(req)?;
                let tid = args.first().and_then(Json::as_i64).unwrap_or(0);
                let idx = args.get(1).and_then(Json::as_i64).unwrap_or(-1) as usize;
                let db = eng.db.as_ref().ok_or_else(|| RpcError::internal("DB unavailable"))?;
                let row = db.query_one("SELECT checklist_json FROM tasks WHERE id = ?", &[SqlValue::Int(tid)]).map_err(RpcError::internal)?.ok_or_else(|| RpcError::not_found("Task not found."))?;
                let mut list = Json::parse(row.get("checklist_json").and_then(SqlValue::as_str).unwrap_or("[]")).ok().and_then(|j| j.as_array().map(|a| a.to_vec())).unwrap_or_default();
                if let Some(item) = list.get_mut(idx) {
                    let cur = item.get("done").and_then(Json::as_bool).unwrap_or(false);
                    item.insert("done", Json::Bool(!cur));
                }
                let out = Json::Array(list);
                let _ = db.execute("UPDATE tasks SET checklist_json = ?, updated_at = ? WHERE id = ?", &[SqlValue::from(out.to_json_string()), SqlValue::Int(now_ts()), SqlValue::Int(tid)]);
                Ok(out)
            });
        }
        {
            let eng = self.clone();
            app.rpc.register_fn("add_task_comment", move |req, args| {
                let u = eng.require_user(req)?;
                let uid = u.get("id").and_then(Json::as_i64).unwrap_or(1);
                let tid = args.first().and_then(Json::as_i64).unwrap_or(0);
                let body = args.get(1).and_then(Json::as_str).unwrap_or("").trim();
                if body.is_empty() {
                    return Err(RpcError::bad_request("Comment cannot be empty."));
                }
                let db = eng.db.as_ref().ok_or_else(|| RpcError::internal("DB unavailable"))?;
                let _ = db.execute(
                    "INSERT INTO task_comments (task_id, user_id, body, created_at) VALUES (?,?,?,?)",
                    &[SqlValue::Int(tid), SqlValue::Int(uid), SqlValue::from(body), SqlValue::Int(now_ts())],
                );
                let det = eng.get_task_detail(tid)?;
                Ok(det.get("comments").cloned().unwrap_or_else(Json::array))
            });
        }
        {
            let eng = self.clone();
            app.rpc.register_fn("save_board_column", move |req, args| {
                let u = eng.require_lead(req)?;
                let actor = u.get("name").and_then(Json::as_str).unwrap_or("Lead");
                let pid = args.first().and_then(Json::as_i64).unwrap_or(1);
                let cid = args.get(1).and_then(Json::as_i64).unwrap_or(0);
                let name = args.get(2).and_then(Json::as_str).unwrap_or("").trim();
                let color = args.get(3).and_then(Json::as_str).unwrap_or("#6366f1");
                let wip = args.get(4).and_then(Json::as_i64).unwrap_or(0).clamp(0, 50);
                if name.len() < 2 {
                    return Err(RpcError::bad_request("Column name must be at least 2 characters."));
                }
                let db = eng.db.as_ref().ok_or_else(|| RpcError::internal("DB unavailable"))?;
                let id = if cid > 0 {
                    let _ = db.execute("UPDATE columns SET name=?, color=?, wip_limit=? WHERE id=?", &[SqlValue::from(name), SqlValue::from(color), SqlValue::Int(wip), SqlValue::Int(cid)]);
                    cid
                } else {
                    let max_pos = db.scalar_int("SELECT COALESCE(MAX(position), 0) FROM columns WHERE project_id = ?", &[SqlValue::Int(pid)]).unwrap_or(0);
                    let slug = name.to_lowercase().replace(' ', "_");
                    db.execute(
                        "INSERT INTO columns (project_id, slug, name, color, wip_limit, position, is_done) VALUES (?,?,?,?,?,?,0)",
                        &[SqlValue::Int(pid), SqlValue::from(slug), SqlValue::from(name), SqlValue::from(color), SqlValue::Int(wip), SqlValue::Int(max_pos + 10)],
                    ).map(|(_, new_id)| new_id).unwrap_or(0)
                };
                eng.log_activity(pid, None, actor, "saved_column", &format!("Saved column '{}' (WIP {})", name, wip));
                eng.live.publish("kanban_board", Json::from_pairs([("columnId", Json::Int(id))]));
                Ok(Json::Int(id))
            });
        }

        // Sprints & Backlog RPCs
        {
            let eng = self.clone();
            app.rpc.register_fn("load_sprints_overview", move |_, args| {
                let code = args.first().and_then(Json::as_str).unwrap_or("SFL");
                Ok(eng.load_sprints_overview(code))
            });
        }
        {
            let eng = self.clone();
            app.rpc.register_fn("assign_task_sprint", move |req, args| {
                let u = eng.require_user(req)?;
                let actor = u.get("name").and_then(Json::as_str).unwrap_or("Member");
                let tid = args.first().and_then(Json::as_i64).unwrap_or(0);
                let sid = args.get(1).and_then(Json::as_i64).unwrap_or(0);
                let db = eng.db.as_ref().ok_or_else(|| RpcError::internal("DB unavailable"))?;
                let _ = db.execute(
                    "UPDATE tasks SET sprint_id = ?, updated_at = ? WHERE id = ?",
                    &[if sid > 0 { SqlValue::Int(sid) } else { SqlValue::Null }, SqlValue::Int(now_ts()), SqlValue::Int(tid)],
                );
                eng.log_activity(1, Some(tid), actor, "sprint_assign", &format!("Assigned task #{} to sprint #{}", tid, sid));
                Ok(Json::Bool(true))
            });
        }
        {
            let eng = self.clone();
            app.rpc.register_fn("create_sprint", move |req, args| {
                let u = eng.require_lead(req)?;
                let actor = u.get("name").and_then(Json::as_str).unwrap_or("Lead");
                let pid = args.first().and_then(Json::as_i64).unwrap_or(1);
                let name = args.get(1).and_then(Json::as_str).unwrap_or("").trim();
                let goal = args.get(2).and_then(Json::as_str).unwrap_or("").trim();
                let start = args.get(3).and_then(Json::as_str).unwrap_or("");
                let end = args.get(4).and_then(Json::as_str).unwrap_or("");
                if name.len() < 2 {
                    return Err(RpcError::bad_request("Sprint name is required."));
                }
                let db = eng.db.as_ref().ok_or_else(|| RpcError::internal("DB unavailable"))?;
                let (_, sid) = db
                    .execute(
                        "INSERT INTO sprints (project_id, name, goal, start_date, end_date, status) VALUES (?,?,?,?,?,'planned')",
                        &[SqlValue::Int(pid), SqlValue::from(name), SqlValue::from(goal), SqlValue::from(start), SqlValue::from(end)],
                    )
                    .map_err(RpcError::internal)?;
                eng.log_activity(pid, None, actor, "created_sprint", &format!("Created sprint '{}'", name));
                Ok(Json::Int(sid))
            });
        }
        {
            let eng = self.clone();
            app.rpc.register_fn("transition_sprint", move |req, args| {
                let u = eng.require_lead(req)?;
                let actor = u.get("name").and_then(Json::as_str).unwrap_or("Lead");
                let sid = args.first().and_then(Json::as_i64).unwrap_or(0);
                let status = args.get(1).and_then(Json::as_str).unwrap_or("active");
                let db = eng.db.as_ref().ok_or_else(|| RpcError::internal("DB unavailable"))?;
                let sp = db.query_one("SELECT project_id, name FROM sprints WHERE id = ?", &[SqlValue::Int(sid)]).map_err(RpcError::internal)?.ok_or_else(|| RpcError::not_found("Sprint not found."))?;
                let pid = sp.get("project_id").and_then(SqlValue::as_i64).unwrap_or(1);
                let sname = sp.get("name").and_then(SqlValue::as_str).unwrap_or("Sprint");
                let mut rolled_over = 0i64;
                if status == "active" {
                    let _ = db.execute("UPDATE sprints SET status='planned' WHERE project_id=? AND status='active'", &[SqlValue::Int(pid)]);
                } else if status == "completed" {
                    let next_planned = db
                        .query_one("SELECT id FROM sprints WHERE project_id=? AND status='planned' AND id!=? ORDER BY id ASC LIMIT 1", &[SqlValue::Int(pid), SqlValue::Int(sid)])
                        .ok()
                        .flatten()
                        .and_then(|r| r.get("id").and_then(SqlValue::as_i64));
                    let unfinished = db
                        .query(
                            "SELECT t.id FROM tasks t JOIN columns c ON c.id = t.column_id WHERE t.sprint_id = ? AND c.is_done = 0",
                            &[SqlValue::Int(sid)],
                        )
                        .unwrap_or_default();
                    for r in &unfinished {
                        if let Some(tid) = r.get("id").and_then(SqlValue::as_i64) {
                            let _ = db.execute("UPDATE tasks SET sprint_id=? WHERE id=?", &[next_planned.map(SqlValue::Int).unwrap_or(SqlValue::Null), SqlValue::Int(tid)]);
                            rolled_over += 1;
                        }
                    }
                }
                let _ = db.execute("UPDATE sprints SET status=? WHERE id=?", &[SqlValue::from(status), SqlValue::Int(sid)]);
                eng.log_activity(pid, None, actor, "sprint_status", &format!("Marked '{}' {}", sname, status));
                Ok(Json::from_pairs([("status", Json::from(status)), ("rolledOver", Json::Int(rolled_over))]))
            });
        }

        // Team & Digest Mailer RPCs
        {
            let eng = self.clone();
            app.rpc.register_fn("load_team_workload", move |_, _| Ok(eng.load_team_workload()));
        }
        {
            let eng = self.clone();
            app.rpc.register_fn("send_sprint_digest", move |req, args| {
                let u = eng.require_lead(req)?;
                let to = args.first().and_then(Json::as_str).unwrap_or("maya@sprintflow.io").trim();
                if !to.contains('@') {
                    return Err(RpcError::bad_request("Please provide a valid email address."));
                }
                let team = eng.load_team_workload();
                let mut preview = format!(
                    "From: SprintFlow Mailer <digest@sprintflow.io>\nTo: {}\nSubject: Weekly Sprint Workload Digest\n\nTeam Utilization Summary:\n",
                    to
                );
                if let Some(members) = team.get("members").and_then(Json::as_array) {
                    for m in members {
                        preview.push_str(&format!(
                            "  - {} ({}): {}/{} pts ({}%) [{}]\n",
                            m.get("name").and_then(Json::as_str).unwrap_or(""),
                            m.get("title").and_then(Json::as_str).unwrap_or(""),
                            m.get("open_pts").and_then(Json::as_i64).unwrap_or(0),
                            m.get("capacity_pts").and_then(Json::as_i64).unwrap_or(20),
                            m.get("utilization_pct").and_then(Json::as_i64).unwrap_or(0),
                            m.get("status").and_then(Json::as_str).unwrap_or(""),
                        ));
                    }
                }
                let mut digests = eng.digests.lock().unwrap();
                digests.push(preview);
                let jid = digests.len() as i64;
                eng.log_activity(1, None, u.get("name").and_then(Json::as_str).unwrap_or("Lead"), "mail_digest", &format!("Sent Sprint Workload Digest email to {}", to));
                Ok(Json::from_pairs([("jobId", Json::Int(jid)), ("to", Json::from(to))]))
            });
        }

        // Insights, Queue Jobs, and Cron RPCs
        {
            let eng = self.clone();
            app.rpc.register_fn("load_insights", move |req, args| {
                let code = args.first().and_then(Json::as_str).unwrap_or("SFL");
                let owner = eng.resolve_user(req).and_then(|u| u.get("email").and_then(Json::as_str).map(String::from)).unwrap_or_else(|| "maya@sprintflow.io".into());
                Ok(eng.load_insights(code, &owner))
            });
        }
        {
            let eng = self.clone();
            app.rpc.register_fn("dispatch_auto_balance", move |req, args| {
                let u = eng.require_lead(req)?;
                let pid = args.first().and_then(Json::as_i64).unwrap_or(1);
                let owner = u.get("email").and_then(Json::as_str).unwrap_or("maya@sprintflow.io");
                let actor = u.get("name").and_then(Json::as_str).unwrap_or("Lead");
                let jid = eng
                    .queue
                    .dispatch(
                        "kanban:auto_balance",
                        Json::from_pairs([("project_id", Json::Int(pid)), ("actor", Json::from(actor))]),
                        DispatchOptions {
                            owner_id: Some(owner.to_string()),
                            ..Default::default()
                        },
                    )
                    .map_err(RpcError::internal)?;
                Ok(Json::from_pairs([("jobId", Json::Int(jid))]))
            });
        }
        {
            let eng = self.clone();
            app.rpc.register_fn("dispatch_project_export", move |req, args| {
                let u = eng.require_user(req)?;
                let pid = args.first().and_then(Json::as_i64).unwrap_or(1);
                let owner = u.get("email").and_then(Json::as_str).unwrap_or("maya@sprintflow.io");
                let actor = u.get("name").and_then(Json::as_str).unwrap_or("Member");
                let jid = eng
                    .queue
                    .dispatch(
                        "kanban:export_csv",
                        Json::from_pairs([("project_id", Json::Int(pid)), ("actor", Json::from(actor))]),
                        DispatchOptions {
                            owner_id: Some(owner.to_string()),
                            ..Default::default()
                        },
                    )
                    .map_err(RpcError::internal)?;
                Ok(Json::from_pairs([("jobId", Json::Int(jid))]))
            });
        }
        {
            let eng = self.clone();
            app.rpc.register_fn("process_kanban_jobs", move |_, args| {
                let max = args.first().and_then(Json::as_i64).unwrap_or(3).clamp(1, 20) as usize;
                let ran = eng.queue.work("default", max);
                Ok(Json::from_pairs([("processed", Json::Int(ran as i64))]))
            });
        }
        {
            let eng = self.clone();
            app.rpc.register_fn("job_progress", move |req, args| {
                let jid = args.first().and_then(Json::as_i64).unwrap_or(0);
                let owner = eng.resolve_user(req).and_then(|u| u.get("email").and_then(Json::as_str).map(String::from));
                let job = eng
                    .queue
                    .progress_for_owner(jid, owner.as_deref())
                    .ok_or_else(|| RpcError::not_found("Job not found."))?;
                Ok(job_to_json(&job))
            });
        }
        {
            let eng = self.clone();
            app.rpc.register_fn("trigger_scheduled_tasks", move |req, _| {
                let u = eng.require_lead(req)?;
                let actor = u.get("name").and_then(Json::as_str).unwrap_or("Lead");
                let ran = vec!["kanban:overdue_digest", "kanban:wip_audit"];
                eng.log_activity(1, None, actor, "cron_run", "Triggered scheduled tasks: kanban:overdue_digest, kanban:wip_audit");
                Ok(Json::from_pairs([("ran", Json::Array(ran.into_iter().map(Json::from).collect()))]))
            });
        }

        // REST API Endpoints
        {
            let eng = self.clone();
            app.get("/api/health", move |_| {
                let projects = eng.db.as_ref().and_then(|d| d.scalar_int("SELECT COUNT(*) FROM projects", &[]).ok()).unwrap_or(0);
                let tasks = eng.db.as_ref().and_then(|d| d.scalar_int("SELECT COUNT(*) FROM tasks", &[]).ok()).unwrap_or(0);
                let users = eng.db.as_ref().and_then(|d| d.scalar_int("SELECT COUNT(*) FROM users", &[]).ok()).unwrap_or(0);
                Response::json(200, &Json::from_pairs([
                    ("ok", Json::Bool(true)),
                    ("app", Json::from("SprintFlow")),
                    ("projects", Json::Int(projects)),
                    ("tasks", Json::Int(tasks)),
                    ("users", Json::Int(users)),
                ]))
            });
        }
        {
            let eng = self.clone();
            app.get("/api/projects/metrics", move |req| {
                let code = req.query.get("project").map(String::as_str).unwrap_or("SFL");
                Response::json(200, &eng.project_metrics_json(code))
            });
        }
        {
            let eng = self.clone();
            app.post("/api/tasks/{taskId}/attachments", move |req| {
                let Some(u) = eng.resolve_user(req) else {
                    return Response::json(401, &Json::from_pairs([("error", Json::from("Sign in to upload attachments."))]));
                };
                let tid: i64 = req.params.get("taskId").and_then(|s| s.parse().ok()).unwrap_or(0);
                let Some(db) = &eng.db else {
                    return Response::json(500, &Json::from_pairs([("error", Json::from("DB unavailable"))]));
                };
                let Some(task) = db.query_one("SELECT project_id, code FROM tasks WHERE id = ?", &[SqlValue::Int(tid)]).ok().flatten() else {
                    return Response::json(404, &Json::from_pairs([("error", Json::from("Task not found."))]));
                };
                let Some(file) = req.files.first() else {
                    return Response::json(422, &Json::from_pairs([("error", Json::from("No file uploaded."))]));
                };
                let allowed = ["png", "jpg", "jpeg", "gif", "webp", "pdf", "txt", "md", "csv", "json", "zip"];
                let ext = file.safe_extension();
                if !ext.is_empty() && !allowed.contains(&ext) {
                    return Response::json(422, &Json::from_pairs([("error", Json::from("File extension not allowed."))]));
                }
                let stored_path = format!("tasks/{}/{}_{}", tid, now_ts(), file.original_name.replace('/', "_"));
                if let Err(e) = eng.storage.put(&stored_path, &file.bytes) {
                    return Response::json(500, &Json::from_pairs([("error", Json::from(e))]));
                }
                let uid = u.get("id").and_then(Json::as_i64).unwrap_or(1);
                let (_, att_id) = db
                    .execute(
                        "INSERT INTO task_attachments (task_id, user_id, file_name, storage_path, mime_type, size_bytes, created_at) VALUES (?,?,?,?,?,?,?)",
                        &[
                            SqlValue::Int(tid),
                            SqlValue::Int(uid),
                            SqlValue::from(file.original_name.as_str()),
                            SqlValue::from(stored_path.as_str()),
                            SqlValue::from(file.sniffed_mime.as_str()),
                            SqlValue::Int(file.size() as i64),
                            SqlValue::Int(now_ts()),
                        ],
                    )
                    .unwrap_or((0, 0));
                let pid = task.get("project_id").and_then(SqlValue::as_i64).unwrap_or(1);
                let tcode = task.get("code").and_then(SqlValue::as_str).unwrap_or("");
                eng.log_activity(pid, Some(tid), u.get("name").and_then(Json::as_str).unwrap_or("Member"), "uploaded_file", &format!("Attached {} to {}", file.original_name, tcode));
                Response::json(201, &Json::from_pairs([
                    ("id", Json::Int(att_id)),
                    ("task_id", Json::Int(tid)),
                    ("file_name", Json::from(file.original_name.as_str())),
                    ("mime_type", Json::from(file.sniffed_mime.as_str())),
                    ("size_bytes", Json::Int(file.size() as i64)),
                    ("download_url", Json::from(format!("/api/attachments/{}/download", att_id))),
                ]))
            });
        }
        {
            let eng = self.clone();
            app.get("/api/attachments/{id}/download", move |req| {
                let id: i64 = req.params.get("id").and_then(|s| s.parse().ok()).unwrap_or(0);
                let Some(db) = &eng.db else { return Response::text(500, "DB unavailable") };
                let Some(att) = db.query_one("SELECT file_name, storage_path, mime_type FROM task_attachments WHERE id = ?", &[SqlValue::Int(id)]).ok().flatten() else {
                    return Response::json(404, &Json::from_pairs([("error", Json::from("Attachment not found."))]));
                };
                let sp = att.get("storage_path").and_then(SqlValue::as_str).unwrap_or("");
                let Ok(Some(bytes)) = eng.storage.get(sp) else {
                    return Response::json(404, &Json::from_pairs([("error", Json::from("Attachment file missing."))]));
                };
                let fname = att.get("file_name").and_then(SqlValue::as_str).unwrap_or("attachment");
                let mime = att.get("mime_type").and_then(SqlValue::as_str).unwrap_or("application/octet-stream");
                let safe_name: String = fname.chars().map(|c| if c.is_ascii_alphanumeric() || matches!(c, '.' | '_' | '-') { c } else { '_' }).collect();
                let mut r = Response::bytes(200, mime, bytes);
                let _ = r.set_header("Content-Disposition", &format!("attachment; filename=\"{}\"", safe_name));
                let _ = r.set_header("Cache-Control", "no-store");
                r
            });
        }
        {
            let eng = self.clone();
            app.get("/api/exports/{jobId}/download", move |req| {
                let jid: i64 = req.params.get("jobId").and_then(|s| s.parse().ok()).unwrap_or(0);
                let Some(job) = eng.queue.progress_for_owner(jid, None) else {
                    return Response::json(404, &Json::from_pairs([("error", Json::from("Export job not found."))]));
                };
                let sp = job.result.as_ref().and_then(|r| r.get("storagePath")).and_then(Json::as_str).unwrap_or("");
                let Ok(Some(bytes)) = eng.storage.get(sp) else {
                    return Response::json(404, &Json::from_pairs([("error", Json::from("CSV file missing."))]));
                };
                let mut r = Response::bytes(200, "text/csv; charset=utf-8", bytes);
                let _ = r.set_header("Content-Disposition", &format!("attachment; filename=\"sprintflow_export_{}.csv\"", jid));
                let _ = r.set_header("Cache-Control", "no-store");
                r
            });
        }

        // Admin Console Panels (exact SprintFlow groups: Dashboard, Users & Team, Board & Tasks)
        admin.register_group(AdminGroupMeta { name: "Dashboard".into(), icon: "stats".into(), order: 1, description: "Workspace health, WIP status, and column distribution".into() });
        admin.register_group(AdminGroupMeta { name: "Users & Team".into(), icon: "users".into(), order: 2, description: "Workspace members, roles, and bulk CSV import".into() });
        admin.register_group(AdminGroupMeta { name: "Board & Tasks".into(), icon: "table".into(), order: 3, description: "Browse tasks and bulk import CSV".into() });

        {
            let eng = self.clone();
            admin.register(AdminItem {
                id: "sf_health".into(), group: "Dashboard".into(), panel_type: AdminPanelType::Stats,
                title: "Workspace Health".into(), description: "Live database record counts and queue depth".into(),
                icon: "stats".into(), order: 1, columns: vec![], confirm: None, danger: false, ability: None,
                submit_label: String::new(), auto_load: true, kind: "admin_rpc".into(), method: "POST".into(),
                path: None, fn_name: "sf_health".into(), source: "kanban".into(),
                handler: Arc::new(move |_, _| {
                    let m = eng.project_metrics_json("SFL");
                    Ok(Json::Array(vec![
                        Json::from_pairs([("label", Json::from("Open Tasks (SFL)")), ("value", m.get("openTasks").cloned().unwrap_or(Json::Int(0)))]),
                        Json::from_pairs([("label", Json::from("Completion %")), ("value", m.get("completionPct").cloned().unwrap_or(Json::Int(0)))]),
                        Json::from_pairs([("label", Json::from("Unassigned")), ("value", m.get("unassignedTasks").cloned().unwrap_or(Json::Int(0)))]),
                        Json::from_pairs([("label", Json::from("WIP Alerts")), ("value", m.get("wipAlerts").cloned().unwrap_or(Json::Int(0)))]),
                    ]))
                }),
            });
        }
        {
            let eng = self.clone();
            admin.register(AdminItem {
                id: "sf_users".into(), group: "Users & Team".into(), panel_type: AdminPanelType::Table,
                title: "Workspace Members".into(), description: "Browse all registered SprintFlow accounts".into(),
                icon: "table".into(), order: 1, columns: vec!["id".into(), "name".into(), "email".into(), "role".into(), "title".into()],
                confirm: None, danger: false, ability: None, submit_label: String::new(), auto_load: true,
                kind: "admin_rpc".into(), method: "POST".into(), path: None, fn_name: "sf_users".into(), source: "kanban".into(),
                handler: Arc::new(move |_, _| Ok(eng.demo_users())),
            });
        }
        {
            let eng = self.clone();
            admin.register(AdminItem {
                id: "sf_import_users".into(), group: "Users & Team".into(), panel_type: AdminPanelType::ImportCsv,
                title: "Import Members CSV".into(), description: "Bulk import workspace members (name,email,role,title)".into(),
                icon: "upload".into(), order: 2, columns: vec!["name".into(), "email".into(), "role".into(), "title".into()],
                confirm: None, danger: false, ability: None, submit_label: "Import Members CSV".into(), auto_load: false,
                kind: "admin_rpc".into(), method: "POST".into(), path: None, fn_name: "sf_import_users".into(), source: "kanban".into(),
                handler: Arc::new(move |_, params| {
                    let csv = params.get("csv").and_then(Json::as_str).unwrap_or("");
                    let rows = parse_csv_rfc4180(csv);
                    let mut imported = 0i64;
                    if let Some(db) = &eng.db {
                        let pw = hash_password("demo1234", 10_000).unwrap_or_else(|_| "demo1234".into());
                        for r in rows.iter().skip(1) {
                            let name = r.first().map(String::as_str).unwrap_or("").trim();
                            let email = r.get(1).map(String::as_str).unwrap_or("").trim().to_lowercase();
                            if name.is_empty() || !email.contains('@') { continue; }
                            let role = r.get(2).map(String::as_str).unwrap_or("member").trim();
                            let title = r.get(3).map(String::as_str).unwrap_or("Engineer").trim();
                            if db.execute("INSERT OR IGNORE INTO users (name,email,password_hash,role,title,avatar_color,capacity_pts) VALUES (?,?,?,?,?,'#6366f1',18)", &[SqlValue::from(name), SqlValue::from(email), SqlValue::from(pw.as_str()), SqlValue::from(role), SqlValue::from(title)]).is_ok() {
                                imported += 1;
                            }
                        }
                    }
                    Ok(Json::from_pairs([("imported", Json::Int(imported))]))
                }),
            });
        }
        {
            let eng = self.clone();
            admin.register(AdminItem {
                id: "sf_tasks".into(), group: "Board & Tasks".into(), panel_type: AdminPanelType::Table,
                title: "All Project Tasks".into(), description: "Tasks across SFL, API, and MOB".into(),
                icon: "table".into(), order: 1, columns: vec!["code".into(), "title".into(), "priority".into(), "type".into(), "story_points".into()],
                confirm: None, danger: false, ability: None, submit_label: String::new(), auto_load: true,
                kind: "admin_rpc".into(), method: "POST".into(), path: None, fn_name: "sf_tasks".into(), source: "kanban".into(),
                handler: Arc::new(move |_, _| {
                    let Some(db) = &eng.db else { return Ok(Json::array()) };
                    let rows = db.query("SELECT code, title, priority, type, story_points FROM tasks ORDER BY id ASC", &[]).unwrap_or_default();
                    Ok(Json::Array(rows.iter().map(row_map_to_json).collect()))
                }),
            });
        }

    }
}

fn job_to_json(j: &crate::queue::JobRecord) -> Json {
    Json::from_pairs([
        ("id", Json::Int(j.id)),
        ("name", Json::from(j.name.as_str())),
        ("status", Json::from(j.status.as_str())),
        ("progress", Json::Int(j.progress_pct as i64)),
        ("message", Json::from(j.progress_msg.as_str())),
        ("error", Json::from(j.last_error.as_deref().unwrap_or(""))),
        ("result", j.result.clone().unwrap_or_else(Json::object)),
    ])
}

fn initials(name: &str) -> String {
    let parts: Vec<&str> = name.split_whitespace().collect();
    if parts.len() >= 2 {
        format!(
            "{}{}",
            parts[0].chars().next().unwrap_or('?').to_uppercase(),
            parts[1].chars().next().unwrap_or('?').to_uppercase()
        )
    } else {
        name.chars().take(2).collect::<String>().to_uppercase()
    }
}

fn row_map_to_json(row: &BTreeMap<String, SqlValue>) -> Json {
    let mut obj = Json::object();
    for (k, v) in row {
        let jv = match v {
            SqlValue::Null => Json::Null,
            SqlValue::Int(i) => Json::Int(*i),
            SqlValue::Float(f) => Json::Float(*f),
            SqlValue::Text(s) => Json::Str(s.clone()),
            SqlValue::Blob(b) => Json::Int(b.len() as i64),
        };
        obj.insert(k.clone(), jv);
    }
    obj
}
