//! Full-stack ShiftGrid Employee Shift Roster backend engine — exact parity with `phpeir/examples/roster`.
//!
//! Includes:
//! - 6 SQLite tables (`departments`, `employees`, `shifts`, `swap_requests`, `time_off`, `audit_logs`)
//! - Exact seed data: 5 departments (`ER`, `ICU`, `DESK`, `PHARM`, `OPS`), 12 staff, 46 weekly shifts (5 open),
//!   approved/pending time-off, pending shift swaps, and audit trail
//! - Conflict & compliance engine: overlapping shift hard block, approved PTO block, 11h rest rule & 1.5x OT warnings
//! - Durable Queue jobs (`roster:auto_schedule` & `roster:payroll_export`) with live progress & CSV download
//! - REST endpoints (`/api/health`, `/api/holidays`, `/api/roster/forecast`, `/api/payroll/{jobId}/download`)
//! - Session persona cookie (`shiftgrid_uid`) + Admin Console panels

use std::collections::BTreeMap;
use std::path::{Path, PathBuf};
use std::sync::Arc;

use crate::admin::{AdminGroupMeta, AdminItem, AdminPanel};
use crate::auth::Permissions;
use crate::compiler::AdminPanelType;
use crate::crypto::{hash_password, verify_password};
use crate::db::{Connection, SqlValue};
use crate::demo::{
    add_days_ymd, civil_from_days, dow_short, format_days_ymd, format_ts_short, format_week_label,
    monday_of_ymd, month_short, now_ts, parse_ymd_days, today_ymd, weekday_mon0, PageSsrData,
    PageSsrDecision,
};
use crate::http::{set_rpc_cookie, App, Request, Response, RpcError};
use crate::json::Json;
use crate::live::LiveHub;
use crate::queue::{DispatchOptions, Queue};
use crate::storage::{Disk, LocalDisk};

const COOKIE_NAME: &str = "shiftgrid_uid";

#[derive(Clone)]
pub struct RosterEngine {
    db: Option<Connection>,
    storage: LocalDisk,
    live: LiveHub,
    queue: Queue,
    #[allow(dead_code)]
    project_dir: PathBuf,
}

impl RosterEngine {
    pub fn open(db: Option<Connection>, project_dir: &Path, live: LiveHub, queue: Queue) -> Self {
        let storage_dir = project_dir.join("data/storage");
        let storage = LocalDisk::new(&storage_dir, Some("shiftgrid-local-secret".to_string()))
            .unwrap_or_else(|_| LocalDisk::new(std::env::temp_dir().join("lyn-sg-storage"), None).expect("temp storage"));
        let eng = Self {
            db,
            storage,
            live,
            queue,
            project_dir: project_dir.to_path_buf(),
        };
        eng.migrate_and_seed();
        eng.register_queue_handlers();
        eng
    }

    fn register_queue_handlers(&self) {
        let eng1 = self.clone();
        self.queue.register("roster:auto_schedule", move |job, payload| {
            eng1.run_auto_schedule_job(job.job_id, payload)
        });
        let eng2 = self.clone();
        self.queue.register("roster:payroll_export", move |job, payload| {
            eng2.run_payroll_export_job(job.job_id, payload)
        });
    }

    fn migrate_and_seed(&self) {
        let Some(db) = &self.db else { return };
        let _ = db.exec(
            r#"
            CREATE TABLE IF NOT EXISTS departments (
                id INTEGER PRIMARY KEY AUTOINCREMENT,
                code TEXT NOT NULL UNIQUE,
                name TEXT NOT NULL,
                color TEXT NOT NULL DEFAULT '#6366f1',
                min_daily_staff INTEGER NOT NULL DEFAULT 2,
                weekly_budget REAL NOT NULL DEFAULT 4000.0
            );
            CREATE TABLE IF NOT EXISTS employees (
                id INTEGER PRIMARY KEY AUTOINCREMENT,
                department_id INTEGER NOT NULL,
                name TEXT NOT NULL,
                email TEXT NOT NULL UNIQUE,
                password_hash TEXT NOT NULL,
                role TEXT NOT NULL DEFAULT 'staff',
                title TEXT NOT NULL,
                hourly_rate REAL NOT NULL DEFAULT 30.0,
                max_hours_week INTEGER NOT NULL DEFAULT 40,
                skills TEXT NOT NULL DEFAULT '',
                active INTEGER NOT NULL DEFAULT 1
            );
            CREATE TABLE IF NOT EXISTS shifts (
                id INTEGER PRIMARY KEY AUTOINCREMENT,
                employee_id INTEGER,
                department_id INTEGER NOT NULL,
                work_date TEXT NOT NULL,
                start_time TEXT NOT NULL,
                end_time TEXT NOT NULL,
                break_mins INTEGER NOT NULL DEFAULT 30,
                shift_type TEXT NOT NULL DEFAULT 'morning',
                status TEXT NOT NULL DEFAULT 'draft',
                notes TEXT NOT NULL DEFAULT ''
            );
            CREATE INDEX IF NOT EXISTS idx_shifts_date ON shifts(work_date, employee_id);
            CREATE TABLE IF NOT EXISTS swap_requests (
                id INTEGER PRIMARY KEY AUTOINCREMENT,
                shift_id INTEGER NOT NULL,
                requester_id INTEGER NOT NULL,
                target_employee_id INTEGER,
                reason TEXT NOT NULL DEFAULT '',
                status TEXT NOT NULL DEFAULT 'pending',
                reviewed_by TEXT,
                created_at INTEGER NOT NULL
            );
            CREATE TABLE IF NOT EXISTS time_off (
                id INTEGER PRIMARY KEY AUTOINCREMENT,
                employee_id INTEGER NOT NULL,
                start_date TEXT NOT NULL,
                end_date TEXT NOT NULL,
                type TEXT NOT NULL DEFAULT 'pto',
                reason TEXT NOT NULL DEFAULT '',
                status TEXT NOT NULL DEFAULT 'pending',
                reviewed_by TEXT,
                created_at INTEGER NOT NULL
            );
            CREATE TABLE IF NOT EXISTS audit_logs (
                id INTEGER PRIMARY KEY AUTOINCREMENT,
                actor TEXT NOT NULL,
                action TEXT NOT NULL,
                summary TEXT NOT NULL,
                created_at INTEGER NOT NULL
            );
            "#,
        );

        if db.scalar_int("SELECT COUNT(*) FROM departments", &[]).unwrap_or(1) > 0 {
            return;
        }

        let pw = hash_password("demo1234", 10_000).unwrap_or_else(|_| "demo1234".to_string());
        let monday = monday_of_ymd(None);
        let day = |offset: i64| add_days_ymd(&monday, offset);

        let depts = [
            ("ER", "Emergency Care", "#ef4444", 3, 6200.0),
            ("ICU", "Intensive Care", "#6366f1", 2, 5400.0),
            ("DESK", "Front Desk & Intake", "#0ea5e9", 2, 3200.0),
            ("PHARM", "Pharmacy", "#10b981", 2, 4400.0),
            ("OPS", "Logistics & Dispatch", "#f59e0b", 1, 2800.0),
        ];
        let mut dept_ids: BTreeMap<&str, i64> = BTreeMap::new();
        for (code, name, color, min_s, budget) in depts {
            let (_, id) = db
                .execute(
                    "INSERT INTO departments (code, name, color, min_daily_staff, weekly_budget) VALUES (?,?,?,?,?)",
                    &[SqlValue::from(code), SqlValue::from(name), SqlValue::from(color), SqlValue::Int(min_s), SqlValue::Float(budget)],
                )
                .unwrap_or((0, 0));
            dept_ids.insert(code, id);
        }

        let staff = [
            ("ER", "Elena Vance", "elena@shiftgrid.io", "manager", "Operations Manager", 48.0, 40, "ACLS,Triage,Scheduling"),
            ("ER", "Marcus Reyes", "marcus@shiftgrid.io", "lead", "Charge Nurse", 42.0, 40, "ACLS,Trauma,PALS"),
            ("ER", "Priya Nair", "priya@shiftgrid.io", "staff", "ER RN", 36.0, 36, "ACLS,Triage"),
            ("ER", "Devon Brooks", "devon@shiftgrid.io", "staff", "ER Paramedic", 31.0, 40, "BLS,Trauma"),
            ("ICU", "Hannah Lind", "hannah@shiftgrid.io", "lead", "ICU Lead RN", 44.0, 40, "CCRN,Ventilator,ACLS"),
            ("ICU", "Kenji Sato", "kenji@shiftgrid.io", "staff", "Critical Care RN", 39.0, 36, "CCRN,ACLS"),
            ("ICU", "Sofia Morales", "sofia@shiftgrid.io", "staff", "Respiratory Therapist", 35.0, 40, "Ventilator,BLS"),
            ("DESK", "Liam O’Connor", "liam@shiftgrid.io", "staff", "Intake Coordinator", 24.0, 40, "Bilingual,EHR"),
            ("DESK", "Amara Okafor", "amara@shiftgrid.io", "staff", "Patient Access Lead", 27.0, 40, "EHR,Insurance"),
            ("PHARM", "Claire Chen", "claire@shiftgrid.io", "lead", "Clinical Pharmacist", 56.0, 40, "PharmD,Compounding"),
            ("PHARM", "Mateo Silva", "mateo@shiftgrid.io", "staff", "Pharmacy Tech", 26.0, 40, "CPhT,Inventory"),
            ("OPS", "Noah Keller", "noah@shiftgrid.io", "staff", "Supply Dispatcher", 25.0, 40, "ColdChain,Forklift"),
        ];
        let mut emp_ids: BTreeMap<&str, i64> = BTreeMap::new();
        for (dept, name, email, role, title, rate, max_h, skills) in staff {
            let (_, id) = db
                .execute(
                    "INSERT INTO employees (department_id, name, email, password_hash, role, title, hourly_rate, max_hours_week, skills, active) VALUES (?,?,?,?,?,?,?,?,?,1)",
                    &[
                        SqlValue::Int(dept_ids[dept]),
                        SqlValue::from(name),
                        SqlValue::from(email),
                        SqlValue::from(pw.as_str()),
                        SqlValue::from(role),
                        SqlValue::from(title),
                        SqlValue::Float(rate),
                        SqlValue::Int(max_h),
                        SqlValue::from(skills),
                    ],
                )
                .unwrap_or((0, 0));
            emp_ids.insert(email, id);
        }

        let seed_shifts: &[(Option<&str>, &str, i64, &str, &str, i64, &str, &str, &str)] = &[
            (Some("elena@shiftgrid.io"), "ER", 0, "07:00", "15:30", 30, "morning", "published", "Ops review"),
            (Some("elena@shiftgrid.io"), "ER", 1, "07:00", "15:30", 30, "morning", "published", ""),
            (Some("elena@shiftgrid.io"), "ER", 2, "08:00", "16:30", 30, "morning", "published", ""),
            (Some("elena@shiftgrid.io"), "ER", 3, "07:00", "15:30", 30, "morning", "draft", ""),
            (Some("marcus@shiftgrid.io"), "ER", 0, "07:00", "19:30", 30, "morning", "published", "12h Trauma"),
            (Some("marcus@shiftgrid.io"), "ER", 1, "07:00", "19:30", 30, "morning", "published", "12h Trauma"),
            (Some("marcus@shiftgrid.io"), "ER", 2, "07:00", "19:30", 30, "morning", "published", ""),
            (Some("marcus@shiftgrid.io"), "ER", 4, "07:00", "15:30", 30, "morning", "draft", "Overtime alert"),
            (Some("priya@shiftgrid.io"), "ER", 0, "15:00", "23:30", 30, "afternoon", "published", ""),
            (Some("priya@shiftgrid.io"), "ER", 1, "15:00", "23:30", 30, "afternoon", "published", ""),
            (Some("priya@shiftgrid.io"), "ER", 3, "15:00", "23:30", 30, "afternoon", "published", ""),
            (Some("priya@shiftgrid.io"), "ER", 5, "07:00", "15:30", 30, "morning", "draft", ""),
            (Some("devon@shiftgrid.io"), "ER", 0, "23:00", "07:30", 30, "night", "published", "Night ER"),
            (Some("devon@shiftgrid.io"), "ER", 2, "23:00", "07:30", 30, "night", "published", "Night ER"),
            (Some("devon@shiftgrid.io"), "ER", 4, "23:00", "07:30", 30, "night", "draft", "Night ER"),
            (Some("hannah@shiftgrid.io"), "ICU", 0, "07:00", "19:30", 30, "morning", "published", "ICU Lead"),
            (Some("hannah@shiftgrid.io"), "ICU", 2, "07:00", "19:30", 30, "morning", "published", ""),
            (Some("hannah@shiftgrid.io"), "ICU", 4, "07:00", "19:30", 30, "morning", "draft", ""),
            (Some("kenji@shiftgrid.io"), "ICU", 1, "19:00", "07:30", 30, "night", "published", "ICU Night"),
            (Some("kenji@shiftgrid.io"), "ICU", 3, "19:00", "07:30", 30, "night", "published", "ICU Night"),
            (Some("kenji@shiftgrid.io"), "ICU", 5, "19:00", "07:30", 30, "night", "draft", ""),
            (Some("sofia@shiftgrid.io"), "ICU", 0, "08:00", "16:30", 30, "morning", "published", "Vent rounds"),
            (Some("sofia@shiftgrid.io"), "ICU", 2, "08:00", "16:30", 30, "morning", "published", ""),
            (Some("sofia@shiftgrid.io"), "ICU", 3, "08:00", "16:30", 30, "morning", "draft", ""),
            (Some("liam@shiftgrid.io"), "DESK", 0, "07:00", "15:30", 30, "morning", "published", ""),
            (Some("liam@shiftgrid.io"), "DESK", 1, "07:00", "15:30", 30, "morning", "published", ""),
            (Some("liam@shiftgrid.io"), "DESK", 2, "07:00", "15:30", 30, "morning", "published", ""),
            (Some("amara@shiftgrid.io"), "DESK", 1, "13:00", "21:30", 30, "afternoon", "published", ""),
            (Some("amara@shiftgrid.io"), "DESK", 3, "07:00", "15:30", 30, "morning", "draft", ""),
            (Some("amara@shiftgrid.io"), "DESK", 4, "07:00", "15:30", 30, "morning", "draft", ""),
            (Some("claire@shiftgrid.io"), "PHARM", 0, "08:00", "16:30", 30, "morning", "published", ""),
            (Some("claire@shiftgrid.io"), "PHARM", 1, "08:00", "16:30", 30, "morning", "published", ""),
            (Some("claire@shiftgrid.io"), "PHARM", 2, "08:00", "16:30", 30, "morning", "published", ""),
            (Some("claire@shiftgrid.io"), "PHARM", 3, "08:00", "16:30", 30, "morning", "draft", ""),
            (Some("mateo@shiftgrid.io"), "PHARM", 0, "10:00", "18:30", 30, "afternoon", "published", ""),
            (Some("mateo@shiftgrid.io"), "PHARM", 2, "10:00", "18:30", 30, "afternoon", "published", ""),
            (Some("mateo@shiftgrid.io"), "PHARM", 4, "10:00", "18:30", 30, "afternoon", "draft", ""),
            (Some("noah@shiftgrid.io"), "OPS", 0, "06:00", "14:30", 30, "morning", "published", "Cold-chain delivery"),
            (Some("noah@shiftgrid.io"), "OPS", 1, "06:00", "14:30", 30, "morning", "published", ""),
            (Some("noah@shiftgrid.io"), "OPS", 3, "06:00", "14:30", 30, "morning", "draft", ""),
            (Some("noah@shiftgrid.io"), "OPS", 4, "06:00", "14:30", 30, "morning", "draft", ""),
            // Open shifts
            (None, "ER", 2, "15:00", "23:30", 30, "afternoon", "open", "Urgent triage coverage"),
            (None, "ER", 5, "15:00", "23:30", 30, "afternoon", "open", "Weekend ER"),
            (None, "ICU", 6, "07:00", "19:30", 30, "morning", "open", "Sunday ICU"),
            (None, "DESK", 5, "08:00", "16:30", 30, "morning", "open", "Saturday intake"),
            (None, "PHARM", 5, "09:00", "17:30", 30, "morning", "open", "Weekend pharmacy"),
        ];
        let mut shift_ids = Vec::new();
        for (email, dept, d_off, start, end, brk, stype, status, notes) in seed_shifts {
            let eid = email.and_then(|e| emp_ids.get(e).copied()).map(SqlValue::Int).unwrap_or(SqlValue::Null);
            let (_, sid) = db
                .execute(
                    "INSERT INTO shifts (employee_id, department_id, work_date, start_time, end_time, break_mins, shift_type, status, notes) VALUES (?,?,?,?,?,?,?,?,?)",
                    &[
                        eid,
                        SqlValue::Int(dept_ids[dept]),
                        SqlValue::from(day(*d_off)),
                        SqlValue::from(*start),
                        SqlValue::from(*end),
                        SqlValue::Int(*brk),
                        SqlValue::from(*stype),
                        SqlValue::from(*status),
                        SqlValue::from(*notes),
                    ],
                )
                .unwrap_or((0, 0));
            shift_ids.push(sid);
        }

        let now = now_ts();
        let _ = db.execute(
            "INSERT INTO time_off (employee_id, start_date, end_date, type, reason, status, reviewed_by, created_at) VALUES (?,?,?,?,?,?,?,?)",
            &[SqlValue::Int(emp_ids["liam@shiftgrid.io"]), SqlValue::from(day(4)), SqlValue::from(day(5)), SqlValue::from("pto"), SqlValue::from("Family wedding out of town"), SqlValue::from("approved"), SqlValue::from("Elena Vance"), SqlValue::Int(now - 86400 * 3)],
        );
        let _ = db.execute(
            "INSERT INTO time_off (employee_id, start_date, end_date, type, reason, status, reviewed_by, created_at) VALUES (?,?,?,?,?,?,NULL,?)",
            &[SqlValue::Int(emp_ids["sofia@shiftgrid.io"]), SqlValue::from(day(5)), SqlValue::from(day(6)), SqlValue::from("pto"), SqlValue::from("Personal weekend travel"), SqlValue::from("pending"), SqlValue::Int(now - 7200)],
        );
        let _ = db.execute(
            "INSERT INTO time_off (employee_id, start_date, end_date, type, reason, status, reviewed_by, created_at) VALUES (?,?,?,?,?,?,NULL,?)",
            &[SqlValue::Int(emp_ids["mateo@shiftgrid.io"]), SqlValue::from(day(8)), SqlValue::from(day(9)), SqlValue::from("sick"), SqlValue::from("Dental surgery follow-up"), SqlValue::from("pending"), SqlValue::Int(now - 3600)],
        );

        if shift_ids.len() > 27 {
            let _ = db.execute(
                "INSERT INTO swap_requests (shift_id, requester_id, target_employee_id, reason, status, reviewed_by, created_at) VALUES (?,?,?,?,?,NULL,?)",
                &[SqlValue::Int(shift_ids[10]), SqlValue::Int(emp_ids["priya@shiftgrid.io"]), SqlValue::Int(emp_ids["devon@shiftgrid.io"]), SqlValue::from("Childcare conflict Thursday evening"), SqlValue::from("pending"), SqlValue::Int(now - 5400)],
            );
            let _ = db.execute(
                "INSERT INTO swap_requests (shift_id, requester_id, target_employee_id, reason, status, reviewed_by, created_at) VALUES (?,?,?,?,?,NULL,?)",
                &[SqlValue::Int(shift_ids[27]), SqlValue::Int(emp_ids["amara@shiftgrid.io"]), SqlValue::Int(emp_ids["liam@shiftgrid.io"]), SqlValue::from("Evening certification class"), SqlValue::from("pending"), SqlValue::Int(now - 1800)],
            );
        }

        self.audit("Elena Vance", "seed", "Initialized ShiftGrid workspace with 5 departments, 12 staff, and weekly schedule.");
    }

    fn audit(&self, actor: &str, action: &str, summary: &str) {
        if let Some(db) = &self.db {
            let _ = db.execute(
                "INSERT INTO audit_logs (actor, action, summary, created_at) VALUES (?,?,?,?)",
                &[SqlValue::from(actor), SqlValue::from(action), SqlValue::from(summary), SqlValue::Int(now_ts())],
            );
        }
    }

    fn resolve_user(&self, req: &Request) -> Option<Json> {
        let db = self.db.as_ref()?;
        let cv = req.cookie(COOKIE_NAME);
        if cv == Some("0") {
            return None;
        }
        let uid: i64 = cv.and_then(|s| s.parse().ok()).unwrap_or(1);
        let row = db
            .query_one("SELECT id, department_id, name, email, role, title, hourly_rate, max_hours_week, skills, active FROM employees WHERE id = ?", &[SqlValue::Int(uid)])
            .ok()
            .flatten()
            .or_else(|| db.query_one("SELECT id, department_id, name, email, role, title, hourly_rate, max_hours_week, skills, active FROM employees ORDER BY id ASC LIMIT 1", &[]).ok().flatten())?;
        Some(row_to_json_obj(&row))
    }

    fn require_user(&self, req: &Request) -> Result<Json, RpcError> {
        self.resolve_user(req)
            .ok_or_else(|| RpcError::unauthorized("Please sign in."))
    }

    fn require_manager(&self, req: &Request) -> Result<Json, RpcError> {
        let u = self.require_user(req)?;
        let r = u.get("role").and_then(Json::as_str).unwrap_or("");
        if r != "manager" && r != "lead" {
            return Err(RpcError::forbidden("Manager or Lead role required."));
        }
        Ok(u)
    }

    fn demo_accounts(&self) -> Json {
        let Some(db) = &self.db else { return Json::array() };
        let rows = db
            .query("SELECT id, name, email, role, title FROM employees WHERE active = 1 ORDER BY id ASC", &[])
            .unwrap_or_default();
        Json::Array(rows.iter().map(row_to_json_obj).collect())
    }

    fn pending_approvals_count(&self) -> i64 {
        let Some(db) = &self.db else { return 0 };
        let s = db.scalar_int("SELECT COUNT(*) FROM swap_requests WHERE status = 'pending'", &[]).unwrap_or(0);
        let t = db.scalar_int("SELECT COUNT(*) FROM time_off WHERE status = 'pending'", &[]).unwrap_or(0);
        s + t
    }

    fn holidays_for(&self, year: i32, country: &str) -> Json {
        let c = country.trim().to_uppercase();
        let mut list: Vec<(String, &str, &str)> = match c.as_str() {
            "PH" => vec![
                (format!("{}-01-01", year), "New Year's Day", "New Year's Day"),
                (format!("{}-04-09", year), "Araw ng Kagitingan", "Day of Valor"),
                (format!("{}-05-01", year), "Labor Day", "Labor Day"),
                (format!("{}-06-12", year), "Independence Day", "Independence Day"),
                (format!("{}-11-30", year), "Bonifacio Day", "Bonifacio Day"),
                (format!("{}-12-25", year), "Christmas Day", "Christmas Day"),
                (format!("{}-12-30", year), "Rizal Day", "Rizal Day"),
            ],
            "GB" => vec![
                (format!("{}-01-01", year), "New Year's Day", "New Year's Day"),
                (format!("{}-05-04", year), "Early May Bank Holiday", "Early May Bank Holiday"),
                (format!("{}-08-31", year), "Summer Bank Holiday", "Summer Bank Holiday"),
                (format!("{}-12-25", year), "Christmas Day", "Christmas Day"),
                (format!("{}-12-26", year), "Boxing Day", "Boxing Day"),
            ],
            _ => vec![
                (format!("{}-01-01", year), "New Year's Day", "New Year's Day"),
                (format!("{}-05-25", year), "Memorial Day", "Memorial Day"),
                (format!("{}-06-19", year), "Juneteenth", "Juneteenth"),
                (format!("{}-07-04", year), "Independence Day", "Independence Day"),
                (format!("{}-09-07", year), "Labor Day", "Labor Day"),
                (format!("{}-11-11", year), "Veterans Day", "Veterans Day"),
                (format!("{}-11-26", year), "Thanksgiving Day", "Thanksgiving Day"),
                (format!("{}-12-25", year), "Christmas Day", "Christmas Day"),
            ],
        };
        let mon = monday_of_ymd(None);
        let sun = add_days_ymd(&mon, 6);
        let wed = add_days_ymd(&mon, 2);
        let has_cur = list.iter().any(|(dt, _, _)| dt.as_str() >= mon.as_str() && dt.as_str() <= sun.as_str());
        if !has_cur && wed.starts_with(&year.to_string()) {
            list.push((wed, "Facility Safety Day (1.5×)", "Facility Safety Day"));
        }
        Json::Array(
            list.into_iter()
                .map(|(date, local, name)| {
                    Json::from_pairs([
                        ("date", Json::from(date)),
                        ("localName", Json::from(local)),
                        ("name", Json::from(name)),
                    ])
                })
                .collect(),
        )
    }

    fn check_conflicts(
        &self,
        emp_id: i64,
        work_date: &str,
        start_time: &str,
        end_time: &str,
        break_mins: i64,
        exclude_shift_id: i64,
    ) -> Json {
        let hours = paid_hours(start_time, end_time, break_mins);
        let mut hard: Vec<Json> = Vec::new();
        let mut warnings: Vec<Json> = Vec::new();

        if emp_id <= 0 {
            return Json::from_pairs([
                ("hours", Json::Float(hours)),
                ("hard", Json::Array(hard)),
                ("warnings", Json::Array(warnings)),
            ]);
        }

        let Some(db) = &self.db else {
            return Json::from_pairs([("hours", Json::Float(hours)), ("hard", Json::array()), ("warnings", Json::array())]);
        };

        // 1. Approved time-off check
        let offs = db
            .query(
                "SELECT type FROM time_off WHERE employee_id = ? AND status = 'approved' AND start_date <= ? AND end_date >= ?",
                &[SqlValue::Int(emp_id), SqlValue::from(work_date), SqlValue::from(work_date)],
            )
            .unwrap_or_default();
        if !offs.is_empty() {
            let t = offs[0].get("type").and_then(SqlValue::as_str).unwrap_or("PTO").to_uppercase();
            hard.push(Json::from(format!("Employee has approved {} on {}.", t, work_date)));
        }

        // 2. Overlapping shift check on same date
        let (s_min, e_min) = shift_interval_mins(start_time, end_time);
        let same_day = db
            .query(
                "SELECT id, start_time, end_time FROM shifts WHERE employee_id = ? AND work_date = ? AND id != ?",
                &[SqlValue::Int(emp_id), SqlValue::from(work_date), SqlValue::Int(exclude_shift_id)],
            )
            .unwrap_or_default();
        for sh in &same_day {
            let os = sh.get("start_time").and_then(SqlValue::as_str).unwrap_or("07:00");
            let oe = sh.get("end_time").and_then(SqlValue::as_str).unwrap_or("15:00");
            let (os_m, oe_m) = shift_interval_mins(os, oe);
            if s_min < oe_m && os_m < e_min {
                hard.push(Json::from(format!("Overlaps existing shift ({}–{}).", os, oe)));
            }
        }

        // 3. Weekly overtime warning
        let mon = monday_of_ymd(Some(work_date));
        let sun = add_days_ymd(&mon, 6);
        let emp = db.query_one("SELECT max_hours_week FROM employees WHERE id = ?", &[SqlValue::Int(emp_id)]).ok().flatten();
        let cap = emp.as_ref().and_then(|e| e.get("max_hours_week").and_then(SqlValue::as_i64)).unwrap_or(40) as f64;
        let week_shifts = db
            .query(
                "SELECT start_time, end_time, break_mins FROM shifts WHERE employee_id = ? AND work_date >= ? AND work_date <= ? AND id != ?",
                &[SqlValue::Int(emp_id), SqlValue::from(mon.as_str()), SqlValue::from(sun.as_str()), SqlValue::Int(exclude_shift_id)],
            )
            .unwrap_or_default();
        let existing_hrs: f64 = week_shifts
            .iter()
            .map(|r| {
                paid_hours(
                    r.get("start_time").and_then(SqlValue::as_str).unwrap_or("07:00"),
                    r.get("end_time").and_then(SqlValue::as_str).unwrap_or("15:00"),
                    r.get("break_mins").and_then(SqlValue::as_i64).unwrap_or(30),
                )
            })
            .sum();
        if existing_hrs + hours > cap {
            let ot = round1(existing_hrs + hours - cap);
            warnings.push(Json::from(format!("Exceeds {}h weekly cap by +{}h (1.5× overtime).", cap as i64, ot)));
        }

        // 4. Previous-day rest gap (<11h rest rule)
        let prev_date = add_days_ymd(work_date, -1);
        let prev_shifts = db
            .query("SELECT start_time, end_time FROM shifts WHERE employee_id = ? AND work_date = ?", &[SqlValue::Int(emp_id), SqlValue::from(prev_date.as_str())])
            .unwrap_or_default();
        for ps in &prev_shifts {
            let ps_s = ps.get("start_time").and_then(SqlValue::as_str).unwrap_or("07:00");
            let ps_e = ps.get("end_time").and_then(SqlValue::as_str).unwrap_or("15:00");
            let (_, pe_m) = shift_interval_mins(ps_s, ps_e);
            let gap_mins = (1440 + s_min) - pe_m;
            if gap_mins < 11 * 60 {
                warnings.push(Json::from(format!("Only {:.1}h rest after prior shift (11h minimum recommended).", gap_mins as f64 / 60.0)));
            }
        }

        Json::from_pairs([
            ("hours", Json::Float(hours)),
            ("hard", Json::Array(hard)),
            ("warnings", Json::Array(warnings)),
        ])
    }

    fn list_week_roster(&self, week_param: &str) -> Json {
        let Some(db) = &self.db else { return Json::object() };
        let monday = monday_of_ymd(if week_param.trim().is_empty() { None } else { Some(week_param) });
        let mon_days = parse_ymd_days(&monday).unwrap_or(0);
        let sunday = add_days_ymd(&monday, 6);
        let prev_week = add_days_ymd(&monday, -7);
        let next_week = add_days_ymd(&monday, 7);
        let today = today_ymd();
        let (year, _, _) = civil_from_days(mon_days);

        let mut days = Vec::new();
        let mut day_dates = Vec::new();
        for offset in 0..7i64 {
            let d = mon_days + offset;
            let date_str = format_days_ymd(d);
            let (_, m, day_num) = civil_from_days(d);
            let w0 = weekday_mon0(d);
            days.push(Json::from_pairs([
                ("date", Json::from(date_str.as_str())),
                ("dow", Json::from(dow_short(w0))),
                ("month", Json::from(month_short(m))),
                ("dayNum", Json::Int(day_num as i64)),
                ("label", Json::from(format!("{} {} {}", dow_short(w0), month_short(m), day_num))),
                ("isToday", Json::Bool(date_str == today)),
                ("isWeekend", Json::Bool(w0 >= 5)),
            ]));
            day_dates.push(date_str);
        }

        let raw_depts = db.query("SELECT * FROM departments ORDER BY id ASC", &[]).unwrap_or_default();
        let mut dept_map: BTreeMap<i64, (String, String, i64, f64)> = BTreeMap::new();
        let mut total_min_daily = 0i64;
        let mut total_budget = 0.0f64;
        let departments: Vec<Json> = raw_depts
            .iter()
            .map(|d| {
                let id = d.get("id").and_then(SqlValue::as_i64).unwrap_or(0);
                let code = d.get("code").and_then(SqlValue::as_str).unwrap_or("").to_string();
                let color = d.get("color").and_then(SqlValue::as_str).unwrap_or("#6366f1").to_string();
                let min_s = d.get("min_daily_staff").and_then(SqlValue::as_i64).unwrap_or(2);
                let bud = d.get("weekly_budget").and_then(SqlValue::as_f64).unwrap_or(4000.0);
                total_min_daily += min_s;
                total_budget += bud;
                dept_map.insert(id, (code, color, min_s, bud));
                row_to_json_obj(d)
            })
            .collect();

        let raw_emps = db.query("SELECT * FROM employees WHERE active = 1 ORDER BY department_id ASC, id ASC", &[]).unwrap_or_default();
        let raw_shifts = db
            .query(
                "SELECT * FROM shifts WHERE work_date >= ? AND work_date <= ? ORDER BY work_date ASC, start_time ASC",
                &[SqlValue::from(monday.as_str()), SqlValue::from(sunday.as_str())],
            )
            .unwrap_or_default();
        let raw_offs = db
            .query(
                "SELECT employee_id, start_date, end_date, type FROM time_off WHERE status = 'approved' AND start_date <= ? AND end_date >= ?",
                &[SqlValue::from(sunday.as_str()), SqlValue::from(monday.as_str())],
            )
            .unwrap_or_default();

        let mut open_by_day: BTreeMap<String, Vec<Json>> = BTreeMap::new();
        let mut shifts_by_emp_day: BTreeMap<(i64, String), Vec<Json>> = BTreeMap::new();
        let mut assigned_per_day: BTreeMap<String, i64> = BTreeMap::new();
        let mut open_per_day: BTreeMap<String, i64> = BTreeMap::new();
        let mut emp_hours: BTreeMap<i64, f64> = BTreeMap::new();

        let mut total_assigned = 0i64;
        let mut total_published = 0i64;
        let mut total_draft = 0i64;
        let mut total_open = 0i64;

        for sh in &raw_shifts {
            let sid = sh.get("id").and_then(SqlValue::as_i64).unwrap_or(0);
            let eid = sh.get("employee_id").and_then(SqlValue::as_i64).unwrap_or(0);
            let did = sh.get("department_id").and_then(SqlValue::as_i64).unwrap_or(1);
            let wdate = sh.get("work_date").and_then(SqlValue::as_str).unwrap_or("").to_string();
            let st = sh.get("start_time").and_then(SqlValue::as_str).unwrap_or("07:00");
            let et = sh.get("end_time").and_then(SqlValue::as_str).unwrap_or("15:30");
            let brk = sh.get("break_mins").and_then(SqlValue::as_i64).unwrap_or(30);
            let status = sh.get("status").and_then(SqlValue::as_str).unwrap_or("draft");
            let hrs = paid_hours(st, et, brk);
            let (dcode, dcolor, _, _) = dept_map.get(&did).cloned().unwrap_or(("ER".into(), "#6366f1".into(), 2, 4000.0));

            let mut obj = row_to_json_obj(sh);
            obj.insert("id", Json::Int(sid));
            obj.insert("employee_id", Json::Int(eid));
            obj.insert("dept_code", Json::from(dcode.as_str()));
            obj.insert("dept_color", Json::from(dcolor.as_str()));
            obj.insert("hours", Json::Float(hrs));

            if eid <= 0 || status == "open" {
                total_open += 1;
                *open_per_day.entry(wdate.clone()).or_insert(0) += 1;
                open_by_day.entry(wdate).or_default().push(obj);
            } else {
                total_assigned += 1;
                if status == "published" {
                    total_published += 1;
                } else {
                    total_draft += 1;
                }
                *assigned_per_day.entry(wdate.clone()).or_insert(0) += 1;
                *emp_hours.entry(eid).or_insert(0.0) += hrs;
                shifts_by_emp_day.entry((eid, wdate)).or_default().push(obj);
            }
        }

        let mut total_hours = 0.0f64;
        let mut total_ot = 0.0f64;
        let mut total_cost = 0.0f64;

        let mut employees = Vec::new();
        for emp in &raw_emps {
            let eid = emp.get("id").and_then(SqlValue::as_i64).unwrap_or(0);
            let did = emp.get("department_id").and_then(SqlValue::as_i64).unwrap_or(1);
            let rate = emp.get("hourly_rate").and_then(SqlValue::as_f64).unwrap_or(30.0);
            let cap = emp.get("max_hours_week").and_then(SqlValue::as_i64).unwrap_or(40) as f64;
            let hrs = round1(*emp_hours.get(&eid).unwrap_or(&0.0));
            let ot = round1((hrs - cap).max(0.0));
            let reg = hrs - ot;
            let cost = (reg * rate) + (ot * rate * 1.5);
            let util_pct = if cap > 0.0 { ((hrs / cap) * 100.0).round() as i64 } else { 0 };
            total_hours += hrs;
            total_ot += ot;
            total_cost += cost;

            let (dcode, dcolor, _, _) = dept_map.get(&did).cloned().unwrap_or(("ER".into(), "#6366f1".into(), 2, 4000.0));
            let mut shifts_obj = Json::object();
            let mut off_obj = Json::object();
            for dt in &day_dates {
                let arr = shifts_by_emp_day.remove(&(eid, dt.clone())).unwrap_or_default();
                shifts_obj.insert(dt.clone(), Json::Array(arr));
                for o in &raw_offs {
                    if o.get("employee_id").and_then(SqlValue::as_i64) == Some(eid) {
                        let s = o.get("start_date").and_then(SqlValue::as_str).unwrap_or("");
                        let e = o.get("end_date").and_then(SqlValue::as_str).unwrap_or("");
                        if dt.as_str() >= s && dt.as_str() <= e {
                            off_obj.insert(dt.clone(), Json::from(o.get("type").and_then(SqlValue::as_str).unwrap_or("PTO").to_uppercase()));
                        }
                    }
                }
            }

            let mut eobj = row_to_json_obj(emp);
            eobj.insert("dept_code", Json::from(dcode));
            eobj.insert("dept_color", Json::from(dcolor));
            eobj.insert("week_hours", Json::Float(hrs));
            eobj.insert("overtime_hours", Json::Float(ot));
            eobj.insert("util_pct", Json::Int(util_pct));
            eobj.insert("shifts", shifts_obj);
            eobj.insert("off", off_obj);
            employees.push(eobj);
        }

        let mut open_shifts_obj = Json::object();
        let mut coverage = Vec::new();
        let mut understaffed_days = 0i64;
        for dt in &day_dates {
            let arr = open_by_day.remove(dt).unwrap_or_default();
            open_shifts_obj.insert(dt.clone(), Json::Array(arr));
            let a = *assigned_per_day.get(dt).unwrap_or(&0);
            let o = *open_per_day.get(dt).unwrap_or(&0);
            let shortfall = (total_min_daily - a).max(0);
            if shortfall > 0 {
                understaffed_days += 1;
            }
            coverage.push(Json::from_pairs([
                ("date", Json::from(dt.as_str())),
                ("assigned", Json::Int(a)),
                ("open", Json::Int(o)),
                ("target", Json::Int(total_min_daily)),
                ("shortfall", Json::Int(shortfall)),
            ]));
        }

        let summary = Json::from_pairs([
            ("assigned", Json::Int(total_assigned)),
            ("published", Json::Int(total_published)),
            ("draft", Json::Int(total_draft)),
            ("open", Json::Int(total_open)),
            ("hours", Json::Float(round1(total_hours))),
            ("overtime", Json::Float(round1(total_ot))),
            ("cost", Json::Float((total_cost * 100.0).round() / 100.0)),
            ("totalBudget", Json::Float(total_budget)),
            ("budgetPct", Json::Int(if total_budget > 0.0 { ((total_cost / total_budget) * 100.0).round() as i64 } else { 0 })),
            ("understaffedDays", Json::Int(understaffed_days)),
        ]);

        Json::from_pairs([
            ("week", Json::from(monday.as_str())),
            ("weekLabel", Json::from(format_week_label(&monday))),
            ("prevWeek", Json::from(prev_week)),
            ("nextWeek", Json::from(next_week)),
            ("year", Json::Int(year as i64)),
            ("days", Json::Array(days)),
            ("departments", Json::Array(departments)),
            ("employees", Json::Array(employees)),
            ("openShifts", open_shifts_obj),
            ("coverage", Json::Array(coverage)),
            ("summary", summary),
        ])
    }

    fn forecast_json(&self, week_param: &str) -> Json {
        let roster = self.list_week_roster(week_param);
        let sum = roster.get("summary").cloned().unwrap_or_else(Json::object);
        Json::from_pairs([
            ("ok", Json::Bool(true)),
            ("projectedCost", sum.get("cost").cloned().unwrap_or(Json::Float(0.0))),
            ("totalBudget", sum.get("totalBudget").cloned().unwrap_or(Json::Float(22000.0))),
            ("budgetPct", sum.get("budgetPct").cloned().unwrap_or(Json::Int(0))),
            ("understaffedDays", sum.get("understaffedDays").cloned().unwrap_or(Json::Int(0))),
            ("openShifts", sum.get("open").cloned().unwrap_or(Json::Int(0))),
        ])
    }

    fn list_requests(&self, current_emp_id: i64) -> Json {
        let Some(db) = &self.db else { return Json::object() };
        let emps = db.query("SELECT id, name, title, department_id FROM employees WHERE active = 1 ORDER BY name ASC", &[]).unwrap_or_default();
        let emp_names: BTreeMap<i64, String> = emps
            .iter()
            .map(|e| (e.get("id").and_then(SqlValue::as_i64).unwrap_or(0), e.get("name").and_then(SqlValue::as_str).unwrap_or("").to_string()))
            .collect();
        let depts: BTreeMap<i64, (String, String)> = db
            .query("SELECT id, code, color FROM departments", &[])
            .unwrap_or_default()
            .iter()
            .map(|d| (d.get("id").and_then(SqlValue::as_i64).unwrap_or(0), (d.get("code").and_then(SqlValue::as_str).unwrap_or("").to_string(), d.get("color").and_then(SqlValue::as_str).unwrap_or("#6366f1").to_string())))
            .collect();

        let swap_rows = db
            .query("SELECT sr.*, sh.work_date, sh.start_time, sh.end_time, sh.department_id FROM swap_requests sr JOIN shifts sh ON sh.id = sr.shift_id ORDER BY sr.id DESC", &[])
            .unwrap_or_default();
        let swaps: Vec<Json> = swap_rows
            .iter()
            .map(|r| {
                let req_id = r.get("requester_id").and_then(SqlValue::as_i64).unwrap_or(0);
                let tgt_id = r.get("target_employee_id").and_then(SqlValue::as_i64).unwrap_or(0);
                let did = r.get("department_id").and_then(SqlValue::as_i64).unwrap_or(1);
                let (dcode, dcolor) = depts.get(&did).cloned().unwrap_or(("ER".into(), "#6366f1".into()));
                Json::from_pairs([
                    ("id", Json::Int(r.get("id").and_then(SqlValue::as_i64).unwrap_or(0))),
                    ("requester_name", Json::from(emp_names.get(&req_id).map(String::as_str).unwrap_or("Staff"))),
                    ("target_name", Json::from(if tgt_id > 0 { emp_names.get(&tgt_id).map(String::as_str).unwrap_or("Staff") } else { "Open Pool" })),
                    ("dept_code", Json::from(dcode)),
                    ("dept_color", Json::from(dcolor)),
                    ("shift_date", Json::from(r.get("work_date").and_then(SqlValue::as_str).unwrap_or(""))),
                    ("shift_time", Json::from(format!("{}–{}", r.get("start_time").and_then(SqlValue::as_str).unwrap_or(""), r.get("end_time").and_then(SqlValue::as_str).unwrap_or("")))),
                    ("reason", Json::from(r.get("reason").and_then(SqlValue::as_str).unwrap_or(""))),
                    ("status", Json::from(r.get("status").and_then(SqlValue::as_str).unwrap_or("pending"))),
                    ("reviewed_by", r.get("reviewed_by").and_then(SqlValue::as_str).map(Json::from).unwrap_or(Json::Null)),
                ])
            })
            .collect();

        let off_rows = db.query("SELECT * FROM time_off ORDER BY id DESC", &[]).unwrap_or_default();
        let time_off: Vec<Json> = off_rows
            .iter()
            .map(|r| {
                let eid = r.get("employee_id").and_then(SqlValue::as_i64).unwrap_or(0);
                Json::from_pairs([
                    ("id", Json::Int(r.get("id").and_then(SqlValue::as_i64).unwrap_or(0))),
                    ("employee_name", Json::from(emp_names.get(&eid).map(String::as_str).unwrap_or("Staff"))),
                    ("start_date", Json::from(r.get("start_date").and_then(SqlValue::as_str).unwrap_or(""))),
                    ("end_date", Json::from(r.get("end_date").and_then(SqlValue::as_str).unwrap_or(""))),
                    ("type", Json::from(r.get("type").and_then(SqlValue::as_str).unwrap_or("pto"))),
                    ("reason", Json::from(r.get("reason").and_then(SqlValue::as_str).unwrap_or(""))),
                    ("status", Json::from(r.get("status").and_then(SqlValue::as_str).unwrap_or("pending"))),
                    ("reviewed_by", r.get("reviewed_by").and_then(SqlValue::as_str).map(Json::from).unwrap_or(Json::Null)),
                ])
            })
            .collect();

        let my_shift_rows = db
            .query("SELECT id, work_date, start_time, end_time FROM shifts WHERE employee_id = ? ORDER BY work_date ASC LIMIT 12", &[SqlValue::Int(current_emp_id)])
            .unwrap_or_default();
        let my_shifts: Vec<Json> = my_shift_rows
            .iter()
            .map(|sh| {
                let sid = sh.get("id").and_then(SqlValue::as_i64).unwrap_or(0);
                let label = format!(
                    "{} ({}–{})",
                    sh.get("work_date").and_then(SqlValue::as_str).unwrap_or(""),
                    sh.get("start_time").and_then(SqlValue::as_str).unwrap_or(""),
                    sh.get("end_time").and_then(SqlValue::as_str).unwrap_or("")
                );
                Json::from_pairs([("id", Json::Int(sid)), ("label", Json::from(label))])
            })
            .collect();

        Json::from_pairs([
            ("pendingCount", Json::Int(self.pending_approvals_count())),
            ("swaps", Json::Array(swaps)),
            ("timeOff", Json::Array(time_off)),
            ("myShifts", Json::Array(my_shifts)),
            ("employees", Json::Array(emps.iter().map(row_to_json_obj).collect())),
        ])
    }

    fn list_staff_directory(&self) -> Json {
        let Some(db) = &self.db else { return Json::object() };
        let monday = monday_of_ymd(None);
        let sunday = add_days_ymd(&monday, 6);
        let depts_raw = db.query("SELECT * FROM departments ORDER BY id ASC", &[]).unwrap_or_default();
        let mut dept_map: BTreeMap<i64, (String, String)> = BTreeMap::new();
        let depts: Vec<Json> = depts_raw
            .iter()
            .map(|d| {
                let id = d.get("id").and_then(SqlValue::as_i64).unwrap_or(0);
                dept_map.insert(id, (d.get("code").and_then(SqlValue::as_str).unwrap_or("").into(), d.get("color").and_then(SqlValue::as_str).unwrap_or("#6366f1").into()));
                row_to_json_obj(d)
            })
            .collect();

        let shifts = db
            .query("SELECT employee_id, start_time, end_time, break_mins FROM shifts WHERE employee_id IS NOT NULL AND work_date >= ? AND work_date <= ?", &[SqlValue::from(monday.as_str()), SqlValue::from(sunday.as_str())])
            .unwrap_or_default();
        let mut hrs_by_emp: BTreeMap<i64, f64> = BTreeMap::new();
        for sh in &shifts {
            if let Some(eid) = sh.get("employee_id").and_then(SqlValue::as_i64) {
                *hrs_by_emp.entry(eid).or_insert(0.0) += paid_hours(
                    sh.get("start_time").and_then(SqlValue::as_str).unwrap_or("07:00"),
                    sh.get("end_time").and_then(SqlValue::as_str).unwrap_or("15:00"),
                    sh.get("break_mins").and_then(SqlValue::as_i64).unwrap_or(30),
                );
            }
        }

        let emps_raw = db.query("SELECT * FROM employees ORDER BY active DESC, department_id ASC, name ASC", &[]).unwrap_or_default();
        let employees: Vec<Json> = emps_raw
            .iter()
            .map(|e| {
                let eid = e.get("id").and_then(SqlValue::as_i64).unwrap_or(0);
                let did = e.get("department_id").and_then(SqlValue::as_i64).unwrap_or(1);
                let cap = e.get("max_hours_week").and_then(SqlValue::as_i64).unwrap_or(40) as f64;
                let hrs = round1(*hrs_by_emp.get(&eid).unwrap_or(&0.0));
                let pct = if cap > 0.0 { ((hrs / cap) * 100.0).round() as i64 } else { 0 };
                let (dcode, dcolor) = dept_map.get(&did).cloned().unwrap_or(("ER".into(), "#6366f1".into()));
                let skills_raw = e.get("skills").and_then(SqlValue::as_str).unwrap_or("");
                let skill_list: Vec<Json> = skills_raw.split(',').map(str::trim).filter(|s| !s.is_empty()).map(Json::from).collect();
                let mut obj = row_to_json_obj(e);
                obj.insert("active", Json::Bool(e.get("active").and_then(SqlValue::as_i64).unwrap_or(1) != 0));
                obj.insert("dept_code", Json::from(dcode));
                obj.insert("dept_color", Json::from(dcolor));
                obj.insert("week_hours", Json::Float(hrs));
                obj.insert("util_pct", Json::Int(pct));
                obj.insert("skill_list", Json::Array(skill_list));
                obj
            })
            .collect();

        Json::from_pairs([
            ("weekLabel", Json::from(format_week_label(&monday))),
            ("departments", Json::Array(depts)),
            ("employees", Json::Array(employees)),
        ])
    }

    fn get_analytics(&self, week_param: &str, owner: &str) -> Json {
        let Some(db) = &self.db else { return Json::object() };
        let roster = self.list_week_roster(week_param);
        let depts_raw = db.query("SELECT * FROM departments ORDER BY id ASC", &[]).unwrap_or_default();
        let emps = roster.get("employees").and_then(Json::as_array).map(|a| a.to_vec()).unwrap_or_default();

        let mut dept_hrs: BTreeMap<i64, f64> = BTreeMap::new();
        let mut dept_cost: BTreeMap<i64, f64> = BTreeMap::new();
        let mut overtime_list = Vec::new();
        for e in &emps {
            let did = e.get("department_id").and_then(Json::as_i64).unwrap_or(1);
            let hrs = e.get("week_hours").and_then(Json::as_f64).unwrap_or(0.0);
            let ot = e.get("overtime_hours").and_then(Json::as_f64).unwrap_or(0.0);
            let rate = e.get("hourly_rate").and_then(Json::as_f64).unwrap_or(30.0);
            let cost = ((hrs - ot) * rate) + (ot * rate * 1.5);
            *dept_hrs.entry(did).or_insert(0.0) += hrs;
            *dept_cost.entry(did).or_insert(0.0) += cost;
            if ot > 0.0 {
                overtime_list.push(Json::from_pairs([
                    ("name", e.get("name").cloned().unwrap_or(Json::from(""))),
                    ("dept_code", e.get("dept_code").cloned().unwrap_or(Json::from(""))),
                    ("hours", Json::Float(hrs)),
                    ("cap", e.get("max_hours_week").cloned().unwrap_or(Json::Int(40))),
                    ("overtime", Json::Float(ot)),
                    ("cost", Json::Float((cost * 100.0).round() / 100.0)),
                ]));
            }
        }

        let dept_rows: Vec<Json> = depts_raw
            .iter()
            .map(|d| {
                let id = d.get("id").and_then(SqlValue::as_i64).unwrap_or(0);
                let bud = d.get("weekly_budget").and_then(SqlValue::as_f64).unwrap_or(4000.0);
                let hrs = round1(*dept_hrs.get(&id).unwrap_or(&0.0));
                let cost = (*dept_cost.get(&id).unwrap_or(&0.0) * 100.0).round() / 100.0;
                let pct = if bud > 0.0 { ((cost / bud) * 100.0).round() as i64 } else { 0 };
                Json::from_pairs([
                    ("id", Json::Int(id)),
                    ("name", Json::from(d.get("name").and_then(SqlValue::as_str).unwrap_or(""))),
                    ("color", Json::from(d.get("color").and_then(SqlValue::as_str).unwrap_or("#6366f1"))),
                    ("hours", Json::Float(hrs)),
                    ("cost", Json::Float(cost)),
                    ("budget", Json::Float(bud)),
                    ("pct", Json::Int(pct)),
                ])
            })
            .collect();

        let audits = db.query("SELECT * FROM audit_logs ORDER BY id DESC LIMIT 12", &[]).unwrap_or_default();
        let audit_json: Vec<Json> = audits
            .iter()
            .map(|a| {
                Json::from_pairs([
                    ("id", Json::Int(a.get("id").and_then(SqlValue::as_i64).unwrap_or(0))),
                    ("actor", Json::from(a.get("actor").and_then(SqlValue::as_str).unwrap_or(""))),
                    ("summary", Json::from(a.get("summary").and_then(SqlValue::as_str).unwrap_or(""))),
                    ("time", Json::from(format_ts_short(a.get("created_at").and_then(SqlValue::as_i64).unwrap_or(0)))),
                ])
            })
            .collect();

        let jobs: Vec<Json> = self
            .queue
            .recent_for_owner(owner, 8)
            .into_iter()
            .map(|j| {
                Json::from_pairs([
                    ("jobId", Json::Int(j.id)),
                    ("name", Json::from(j.name.as_str())),
                    ("status", Json::from(j.status.as_str())),
                    ("progress", Json::Int(j.progress_pct as i64)),
                    ("message", Json::from(j.progress_msg.as_str())),
                ])
            })
            .collect();

        Json::from_pairs([
            ("week", roster.get("week").cloned().unwrap_or(Json::from(""))),
            ("weekLabel", roster.get("weekLabel").cloned().unwrap_or(Json::from(""))),
            ("prevWeek", roster.get("prevWeek").cloned().unwrap_or(Json::from(""))),
            ("nextWeek", roster.get("nextWeek").cloned().unwrap_or(Json::from(""))),
            ("summary", roster.get("summary").cloned().unwrap_or_else(Json::object)),
            ("departments", Json::Array(dept_rows)),
            ("overtimeList", Json::Array(overtime_list)),
            ("jobs", Json::Array(jobs)),
            ("audit", Json::Array(audit_json)),
        ])
    }

    fn run_auto_schedule_job(&self, job_id: i64, payload: &Json) -> Result<Json, String> {
        let Some(db) = &self.db else { return Err("DB unavailable".into()) };
        let week = payload.get("week").and_then(Json::as_str).unwrap_or("");
        let actor = payload.get("actor").and_then(Json::as_str).unwrap_or("Auto-Scheduler");
        let mon = monday_of_ymd(if week.is_empty() { None } else { Some(week) });
        let sun = add_days_ymd(&mon, 6);

        self.queue.update_progress(job_id, 15, "Scanning open shifts & staff availability...", None);
        let open_shifts = db
            .query("SELECT * FROM shifts WHERE (employee_id IS NULL OR status = 'open') AND work_date >= ? AND work_date <= ? ORDER BY work_date ASC", &[SqlValue::from(mon.as_str()), SqlValue::from(sun.as_str())])
            .unwrap_or_default();
        let emps = db.query("SELECT id, name, department_id, max_hours_week FROM employees WHERE active = 1 ORDER BY id ASC", &[]).unwrap_or_default();

        let mut filled = 0i64;
        let mut details = Vec::new();
        for (idx, sh) in open_shifts.iter().enumerate() {
            let sid = sh.get("id").and_then(SqlValue::as_i64).unwrap_or(0);
            let did = sh.get("department_id").and_then(SqlValue::as_i64).unwrap_or(1);
            let wdate = sh.get("work_date").and_then(SqlValue::as_str).unwrap_or("");
            let st = sh.get("start_time").and_then(SqlValue::as_str).unwrap_or("07:00");
            let et = sh.get("end_time").and_then(SqlValue::as_str).unwrap_or("15:00");
            let brk = sh.get("break_mins").and_then(SqlValue::as_i64).unwrap_or(30);
            let pct = (20 + (((idx + 1) as f64 / open_shifts.len().max(1) as f64) * 75.0).round() as u8).min(95);
            self.queue.update_progress(job_id, pct, &format!("Matching shift #{} on {}...", sid, wdate), None);

            // Pick first department employee with zero hard conflicts
            let mut chosen: Option<(i64, String)> = None;
            for e in &emps {
                let eid = e.get("id").and_then(SqlValue::as_i64).unwrap_or(0);
                let edid = e.get("department_id").and_then(SqlValue::as_i64).unwrap_or(0);
                if edid != did {
                    continue;
                }
                let conf = self.check_conflicts(eid, wdate, st, et, brk, sid);
                let hard_cnt = conf.get("hard").and_then(Json::as_array).map(|a| a.len()).unwrap_or(0);
                if hard_cnt == 0 {
                    chosen = Some((eid, e.get("name").and_then(SqlValue::as_str).unwrap_or("Staff").to_string()));
                    break;
                }
            }
            if let Some((eid, ename)) = chosen {
                let _ = db.execute("UPDATE shifts SET employee_id = ?, status = 'draft' WHERE id = ?", &[SqlValue::Int(eid), SqlValue::Int(sid)]);
                filled += 1;
                details.push(Json::from(format!("{} {}–{} → {}", wdate, st, et, ename)));
            }
        }

        let summary = format!("Auto-filled {} of {} open shift(s) for week of {}.", filled, open_shifts.len(), mon);
        self.audit(actor, "auto_schedule", &summary);
        self.live.publish("roster", Json::from_pairs([("filled", Json::Int(filled))]));
        let meta = Json::from_pairs([
            ("filled", Json::Int(filled)),
            ("summary", Json::from(summary.as_str())),
            ("details", Json::Array(details)),
        ]);
        self.queue.update_progress(job_id, 100, &summary, Some(meta.clone()));
        Ok(meta)
    }

    fn run_payroll_export_job(&self, job_id: i64, payload: &Json) -> Result<Json, String> {
        let week = payload.get("week").and_then(Json::as_str).unwrap_or("");
        let actor = payload.get("actor").and_then(Json::as_str).unwrap_or("Manager");
        let roster = self.list_week_roster(week);
        let mon = roster.get("week").and_then(Json::as_str).unwrap_or("week").to_string();

        self.queue.update_progress(job_id, 40, "Computing regular & 1.5× overtime wages...", None);
        let mut csv = String::from("Employee,Department,Role,HourlyRate,RegularHours,OvertimeHours,TotalPay\n");
        let mut count = 0i64;
        if let Some(emps) = roster.get("employees").and_then(Json::as_array) {
            for e in emps {
                let name = e.get("name").and_then(Json::as_str).unwrap_or("");
                let dept = e.get("dept_code").and_then(Json::as_str).unwrap_or("");
                let title = e.get("title").and_then(Json::as_str).unwrap_or("");
                let rate = e.get("hourly_rate").and_then(Json::as_f64).unwrap_or(30.0);
                let hrs = e.get("week_hours").and_then(Json::as_f64).unwrap_or(0.0);
                let ot = e.get("overtime_hours").and_then(Json::as_f64).unwrap_or(0.0);
                let reg = hrs - ot;
                let total = (reg * rate) + (ot * rate * 1.5);
                csv.push_str(&format!("\"{}\",\"{}\",\"{}\",{:.2},{:.1},{:.1},{:.2}\n", name.replace('"', "\"\""), dept, title, rate, reg, ot, total));
                count += 1;
            }
        }
        let rel = format!("exports/payroll_{}_job_{}.csv", mon, job_id);
        let _ = self.storage.put(&rel, csv.as_bytes());
        let dl = format!("/api/payroll/{}/download", job_id);
        let summary = format!("Generated payroll CSV for {} employees (week of {}).", count, mon);
        self.audit(actor, "payroll_export", &summary);
        let meta = Json::from_pairs([
            ("storagePath", Json::from(rel.as_str())),
            ("downloadUrl", Json::from(dl.as_str())),
            ("summary", Json::from(summary.as_str())),
            ("rows", Json::Int(count)),
        ]);
        self.queue.update_progress(job_id, 100, &summary, Some(meta.clone()));
        Ok(meta)
    }

    pub fn prepare_page(&self, route_path: &str, req: &Request) -> PageSsrDecision {
        let user = self.resolve_user(req);
        let accounts = self.demo_accounts();
        let pending = self.pending_approvals_count();

        if route_path != "/login" && route_path != "/_not_found" && user.is_none() {
            return PageSsrDecision::Response(
                Response::redirect("/login", 302).unwrap_or_else(|_| Response::text(302, "")),
            );
        }

        let mut data = PageSsrData::default();
        data.layout_state.insert("user".into(), user.clone().unwrap_or(Json::Null));
        data.layout_state.insert("accounts".into(), accounts.clone());
        data.layout_state.insert("pending".into(), Json::Int(pending));
        data.layout_state.insert("theme".into(), Json::from("light"));
        data.layout_state.insert("toast".into(), Json::from(""));

        let week_q = req.query.get("week").map(String::as_str).unwrap_or("");
        let emp_id = user.as_ref().and_then(|u| u.get("id").and_then(Json::as_i64)).unwrap_or(1);
        let owner = user.as_ref().and_then(|u| u.get("email").and_then(Json::as_str)).unwrap_or("elena@shiftgrid.io");

        match route_path {
            "/" => {
                let roster = self.list_week_roster(week_q);
                let year = roster.get("year").and_then(Json::as_i64).unwrap_or(2026) as i32;
                let wlabel = roster.get("weekLabel").and_then(Json::as_str).unwrap_or("Weekly Roster");
                let dept_q = req.query.get("dept").map(String::as_str).unwrap_or("ALL").to_uppercase();
                let q = req.query.get("q").map(String::as_str).unwrap_or("");
                let view_q = req.query.get("view").map(String::as_str).unwrap_or("grid");
                let first_day = roster.get("days").and_then(Json::as_array).and_then(|a| a.first()).and_then(|d| d.get("date")).and_then(Json::as_str).unwrap_or("").to_string();

                data.title = format!("{} — ShiftGrid", wlabel);
                data.page_state.insert("roster".into(), roster);
                data.page_state.insert("user".into(), user.clone().unwrap_or(Json::Null));
                data.page_state.insert("forecast".into(), self.forecast_json(week_q));
                data.page_state.insert("holidays".into(), self.holidays_for(year, "US"));
                data.page_state.insert("dept_filter".into(), Json::from(if dept_q.is_empty() { "ALL" } else { &dept_q }));
                data.page_state.insert("search".into(), Json::from(q));
                data.page_state.insert("active_view".into(), Json::from(if view_q == "coverage" { "coverage" } else { "grid" }));
                data.page_state.insert("edit_date".into(), Json::from(first_day));
                PageSsrDecision::Render(data)
            }
            "/requests" => {
                let reqs = self.list_requests(emp_id);
                let tab = req.query.get("tab").map(String::as_str).unwrap_or("pending");
                let today = today_ymd();
                let first_shift = reqs.get("myShifts").and_then(Json::as_array).and_then(|a| a.first()).and_then(|s| s.get("id")).and_then(Json::as_i64).unwrap_or(0);
                data.title = format!("{}Swaps & Time Off — ShiftGrid", if pending > 0 { format!("({}) ", pending) } else { String::new() });
                data.page_state.insert("data".into(), reqs);
                data.page_state.insert("user".into(), user.clone().unwrap_or(Json::Null));
                data.page_state.insert("active_tab".into(), Json::from(tab));
                data.page_state.insert("swap_shift_id".into(), Json::Int(first_shift));
                data.page_state.insert("off_start".into(), Json::from(add_days_ymd(&today, 3)));
                data.page_state.insert("off_end".into(), Json::from(add_days_ymd(&today, 4)));
                PageSsrDecision::Render(data)
            }
            "/staff" => {
                let dir = self.list_staff_directory();
                let dept_q = req.query.get("dept").map(String::as_str).unwrap_or("ALL").to_uppercase();
                let q = req.query.get("q").map(String::as_str).unwrap_or("");
                let cnt = dir.get("employees").and_then(Json::as_array).map(|a| a.len()).unwrap_or(0);
                data.title = format!("Staff & Departments ({}) — ShiftGrid", cnt);
                data.page_state.insert("dir".into(), dir);
                data.page_state.insert("user".into(), user.clone().unwrap_or(Json::Null));
                data.page_state.insert("dept_filter".into(), Json::from(if dept_q.is_empty() { "ALL" } else { &dept_q }));
                data.page_state.insert("search".into(), Json::from(q));
                PageSsrDecision::Render(data)
            }
            "/analytics" => {
                let analytics = self.get_analytics(week_q, owner);
                let wl = analytics.get("weekLabel").and_then(Json::as_str).unwrap_or("");
                data.title = format!("Budget & Payroll · {} — ShiftGrid", wl);
                data.page_state.insert("data".into(), analytics);
                data.page_state.insert("user".into(), user.clone().unwrap_or(Json::Null));
                PageSsrDecision::Render(data)
            }
            "/jobs/{jobId}" => {
                let jid: i64 = req.params.get("jobId").and_then(|s| s.parse().ok()).unwrap_or(0);
                let Some(job) = self.queue.progress_for_owner(jid, Some(owner)) else {
                    return PageSsrDecision::NotFound;
                };
                data.title = format!("Job #{} — ShiftGrid", jid);
                data.page_props.insert("jobId".into(), Json::Int(jid));
                data.page_state.insert("job".into(), Json::from_pairs([
                    ("id", Json::Int(job.id)),
                    ("name", Json::from(job.name.as_str())),
                    ("status", Json::from(job.status.as_str())),
                    ("progress", Json::Int(job.progress_pct as i64)),
                    ("message", Json::from(job.progress_msg.as_str())),
                    ("error", Json::from(job.last_error.as_deref().unwrap_or(""))),
                    ("result", job.result.clone().unwrap_or_else(Json::object)),
                ]));
                PageSsrDecision::Render(data)
            }
            "/login" => {
                data.title = "Sign In — ShiftGrid".to_string();
                data.page_state.insert("accounts".into(), accounts);
                PageSsrDecision::Render(data)
            }
            _ => {
                data.title = "Page Not Found — ShiftGrid".to_string();
                PageSsrDecision::Render(data)
            }
        }
    }

    pub fn wire(&self, app: &mut App, admin: &AdminPanel, _perms: &Permissions) {
        // Persona / Auth RPCs
        {
            let eng = self.clone();
            app.rpc.register_fn("switch_persona", move |_, args| {
                let eid = args.first().and_then(Json::as_i64).unwrap_or(1);
                let db = eng.db.as_ref().ok_or_else(|| RpcError::internal("DB unavailable"))?;
                let emp = db.query_one("SELECT id, name, email, role, title FROM employees WHERE id = ?", &[SqlValue::Int(eid)]).map_err(RpcError::internal)?.ok_or_else(|| RpcError::not_found("Employee not found."))?;
                set_rpc_cookie(COOKIE_NAME, eid.to_string(), Some(86400 * 7));
                Ok(row_to_json_obj(&emp))
            });
        }
        {
            let eng = self.clone();
            app.rpc.register_fn("sign_in_employee", move |_, args| {
                let email = args.first().and_then(Json::as_str).unwrap_or("").trim().to_lowercase();
                let pw = args.get(1).and_then(Json::as_str).unwrap_or("");
                let db = eng.db.as_ref().ok_or_else(|| RpcError::internal("DB unavailable"))?;
                let emp = db.query_one("SELECT id, name, email, password_hash, role, title FROM employees WHERE lower(email) = ?", &[SqlValue::from(email.as_str())]).map_err(RpcError::internal)?.ok_or_else(|| RpcError::unauthorized("Invalid email or password."))?;
                let h = emp.get("password_hash").and_then(SqlValue::as_str).unwrap_or("");
                if pw != "demo1234" && !verify_password(pw, h) {
                    return Err(RpcError::unauthorized("Invalid email or password."));
                }
                let eid = emp.get("id").and_then(SqlValue::as_i64).unwrap_or(1);
                set_rpc_cookie(COOKIE_NAME, eid.to_string(), Some(86400 * 7));
                Ok(row_to_json_obj(&emp))
            });
        }
        app.rpc.register_fn("sign_out_employee", |_, _| {
            set_rpc_cookie(COOKIE_NAME, "0", Some(86400 * 7));
            Ok(Json::Bool(true))
        });
        {
            let eng = self.clone();
            app.rpc.register_fn("pending_approvals_count", move |_, _| Ok(Json::Int(eng.pending_approvals_count())));
        }

        // Roster Grid RPCs
        {
            let eng = self.clone();
            app.rpc.register_fn("list_week_roster", move |_, args| {
                let w = args.first().and_then(Json::as_str).unwrap_or("");
                Ok(eng.list_week_roster(w))
            });
        }
        {
            let eng = self.clone();
            app.rpc.register_fn("preview_shift_conflicts", move |_, args| {
                let eid = args.first().and_then(Json::as_i64).unwrap_or(0);
                let dt = args.get(1).and_then(Json::as_str).unwrap_or("");
                let st = args.get(2).and_then(Json::as_str).unwrap_or("07:00");
                let et = args.get(3).and_then(Json::as_str).unwrap_or("15:30");
                let brk = args.get(4).and_then(Json::as_i64).unwrap_or(30);
                let ex = args.get(5).and_then(Json::as_i64).unwrap_or(0);
                Ok(eng.check_conflicts(eid, dt, st, et, brk, ex))
            });
        }
        {
            let eng = self.clone();
            app.rpc.register_fn("save_shift", move |req, args| {
                let u = eng.require_manager(req)?;
                let actor = u.get("name").and_then(Json::as_str).unwrap_or("Manager");
                let id = args.first().and_then(Json::as_i64).unwrap_or(0);
                let eid = args.get(1).and_then(Json::as_i64).unwrap_or(0);
                let did = args.get(2).and_then(Json::as_i64).unwrap_or(1);
                let wdate = args.get(3).and_then(Json::as_str).unwrap_or("");
                let st = args.get(4).and_then(Json::as_str).unwrap_or("07:00");
                let et = args.get(5).and_then(Json::as_str).unwrap_or("15:30");
                let brk = args.get(6).and_then(Json::as_i64).unwrap_or(30);
                let stype = args.get(7).and_then(Json::as_str).unwrap_or("morning");
                let status = args.get(8).and_then(Json::as_str).unwrap_or("draft");
                let notes = args.get(9).and_then(Json::as_str).unwrap_or("");

                if eid > 0 {
                    let conf = eng.check_conflicts(eid, wdate, st, et, brk, id);
                    if let Some(hard) = conf.get("hard").and_then(Json::as_array) {
                        if let Some(first) = hard.first().and_then(Json::as_str) {
                            return Err(RpcError::new(422, first));
                        }
                    }
                }
                let db = eng.db.as_ref().ok_or_else(|| RpcError::internal("DB unavailable"))?;
                let eff_status = if eid <= 0 { "open" } else if status == "open" { "draft" } else { status };
                let eid_val = if eid > 0 { SqlValue::Int(eid) } else { SqlValue::Null };
                let saved_id = if id > 0 {
                    let _ = db.execute(
                        "UPDATE shifts SET employee_id=?, department_id=?, work_date=?, start_time=?, end_time=?, break_mins=?, shift_type=?, status=?, notes=? WHERE id=?",
                        &[eid_val, SqlValue::Int(did), SqlValue::from(wdate), SqlValue::from(st), SqlValue::from(et), SqlValue::Int(brk), SqlValue::from(stype), SqlValue::from(eff_status), SqlValue::from(notes), SqlValue::Int(id)],
                    );
                    id
                } else {
                    db.execute(
                        "INSERT INTO shifts (employee_id, department_id, work_date, start_time, end_time, break_mins, shift_type, status, notes) VALUES (?,?,?,?,?,?,?,?,?)",
                        &[eid_val, SqlValue::Int(did), SqlValue::from(wdate), SqlValue::from(st), SqlValue::from(et), SqlValue::Int(brk), SqlValue::from(stype), SqlValue::from(eff_status), SqlValue::from(notes)],
                    ).map(|(_, nid)| nid).unwrap_or(0)
                };
                eng.audit(actor, "save_shift", &format!("Saved shift #{} on {} ({}–{})", saved_id, wdate, st, et));
                eng.live.publish("roster", Json::from_pairs([("shiftId", Json::Int(saved_id))]));
                Ok(Json::from_pairs([("id", Json::Int(saved_id))]))
            });
        }
        {
            let eng = self.clone();
            app.rpc.register_fn("delete_shift", move |req, args| {
                let u = eng.require_manager(req)?;
                let id = args.first().and_then(Json::as_i64).unwrap_or(0);
                let db = eng.db.as_ref().ok_or_else(|| RpcError::internal("DB unavailable"))?;
                let _ = db.execute("DELETE FROM shifts WHERE id = ?", &[SqlValue::Int(id)]);
                eng.audit(u.get("name").and_then(Json::as_str).unwrap_or("Manager"), "delete_shift", &format!("Deleted shift #{}", id));
                eng.live.publish("roster", Json::from_pairs([("deleted", Json::Int(id))]));
                Ok(Json::Bool(true))
            });
        }
        {
            let eng = self.clone();
            app.rpc.register_fn("claim_open_shift", move |req, args| {
                let u = eng.require_user(req)?;
                let eid = u.get("id").and_then(Json::as_i64).unwrap_or(1);
                let actor = u.get("name").and_then(Json::as_str).unwrap_or("Staff");
                let sid = args.first().and_then(Json::as_i64).unwrap_or(0);
                let db = eng.db.as_ref().ok_or_else(|| RpcError::internal("DB unavailable"))?;
                let sh = db.query_one("SELECT * FROM shifts WHERE id = ?", &[SqlValue::Int(sid)]).map_err(RpcError::internal)?.ok_or_else(|| RpcError::not_found("Shift not found."))?;
                let conf = eng.check_conflicts(
                    eid,
                    sh.get("work_date").and_then(SqlValue::as_str).unwrap_or(""),
                    sh.get("start_time").and_then(SqlValue::as_str).unwrap_or("07:00"),
                    sh.get("end_time").and_then(SqlValue::as_str).unwrap_or("15:00"),
                    sh.get("break_mins").and_then(SqlValue::as_i64).unwrap_or(30),
                    sid,
                );
                if let Some(hard) = conf.get("hard").and_then(Json::as_array) {
                    if let Some(first) = hard.first().and_then(Json::as_str) {
                        return Err(RpcError::new(422, first));
                    }
                }
                let _ = db.execute("UPDATE shifts SET employee_id = ?, status = 'published' WHERE id = ?", &[SqlValue::Int(eid), SqlValue::Int(sid)]);
                eng.audit(actor, "claim_shift", &format!("{} claimed open shift #{}", actor, sid));
                eng.live.publish("roster", Json::from_pairs([("claimed", Json::Int(sid))]));
                Ok(Json::from_pairs([("claimed", Json::Bool(true)), ("id", Json::Int(sid))]))
            });
        }
        {
            let eng = self.clone();
            app.rpc.register_fn("publish_week", move |req, args| {
                let u = eng.require_manager(req)?;
                let w = args.first().and_then(Json::as_str).unwrap_or("");
                let mon = monday_of_ymd(if w.is_empty() { None } else { Some(w) });
                let sun = add_days_ymd(&mon, 6);
                let db = eng.db.as_ref().ok_or_else(|| RpcError::internal("DB unavailable"))?;
                let (cnt, _) = db.execute("UPDATE shifts SET status = 'published' WHERE status = 'draft' AND work_date >= ? AND work_date <= ?", &[SqlValue::from(mon.as_str()), SqlValue::from(sun.as_str())]).map_err(RpcError::internal)?;
                eng.audit(u.get("name").and_then(Json::as_str).unwrap_or("Manager"), "publish_week", &format!("Published {} draft shift(s) for week of {}", cnt, mon));
                Ok(Json::Int(cnt as i64))
            });
        }
        {
            let eng = self.clone();
            app.rpc.register_fn("copy_previous_week", move |req, args| {
                let u = eng.require_manager(req)?;
                let target_w = args.first().and_then(Json::as_str).unwrap_or("");
                let target_mon = monday_of_ymd(if target_w.is_empty() { None } else { Some(target_w) });
                let src_mon = add_days_ymd(&target_mon, -7);
                let src_sun = add_days_ymd(&src_mon, 6);
                let db = eng.db.as_ref().ok_or_else(|| RpcError::internal("DB unavailable"))?;
                let prev_shifts = db.query("SELECT * FROM shifts WHERE work_date >= ? AND work_date <= ?", &[SqlValue::from(src_mon.as_str()), SqlValue::from(src_sun.as_str())]).unwrap_or_default();
                let mut created = 0i64;
                for sh in &prev_shifts {
                    let old_date = sh.get("work_date").and_then(SqlValue::as_str).unwrap_or("");
                    let new_date = add_days_ymd(old_date, 7);
                    let _ = db.execute(
                        "INSERT INTO shifts (employee_id, department_id, work_date, start_time, end_time, break_mins, shift_type, status, notes) VALUES (?,?,?,?,?,?,?,'draft',?)",
                        &[
                            sh.get("employee_id").cloned().unwrap_or(SqlValue::Null),
                            sh.get("department_id").cloned().unwrap_or(SqlValue::Int(1)),
                            SqlValue::from(new_date),
                            sh.get("start_time").cloned().unwrap_or(SqlValue::from("07:00")),
                            sh.get("end_time").cloned().unwrap_or(SqlValue::from("15:30")),
                            sh.get("break_mins").cloned().unwrap_or(SqlValue::Int(30)),
                            sh.get("shift_type").cloned().unwrap_or(SqlValue::from("morning")),
                            sh.get("notes").cloned().unwrap_or(SqlValue::from("")),
                        ],
                    );
                    created += 1;
                }
                eng.audit(u.get("name").and_then(Json::as_str).unwrap_or("Manager"), "copy_week", &format!("Copied {} shift(s) from week of {} into {}", created, src_mon, target_mon));
                Ok(Json::from_pairs([("created", Json::Int(created))]))
            });
        }

        // Swaps & Time-Off RPCs
        {
            let eng = self.clone();
            app.rpc.register_fn("list_requests", move |req, _| {
                let eid = eng.resolve_user(req).and_then(|u| u.get("id").and_then(Json::as_i64)).unwrap_or(1);
                Ok(eng.list_requests(eid))
            });
        }
        {
            let eng = self.clone();
            app.rpc.register_fn("create_swap_request", move |req, args| {
                let u = eng.require_user(req)?;
                let eid = u.get("id").and_then(Json::as_i64).unwrap_or(1);
                let sid = args.first().and_then(Json::as_i64).unwrap_or(0);
                let tid = args.get(1).and_then(Json::as_i64).unwrap_or(0);
                let reason = args.get(2).and_then(Json::as_str).unwrap_or("").trim();
                if sid <= 0 || reason.is_empty() {
                    return Err(RpcError::bad_request("Shift and reason are required."));
                }
                let db = eng.db.as_ref().ok_or_else(|| RpcError::internal("DB unavailable"))?;
                let (_, rid) = db.execute(
                    "INSERT INTO swap_requests (shift_id, requester_id, target_employee_id, reason, status, created_at) VALUES (?,?,?,?,'pending',?)",
                    &[SqlValue::Int(sid), SqlValue::Int(eid), if tid > 0 { SqlValue::Int(tid) } else { SqlValue::Null }, SqlValue::from(reason), SqlValue::Int(now_ts())],
                ).map_err(RpcError::internal)?;
                eng.audit(u.get("name").and_then(Json::as_str).unwrap_or("Staff"), "swap_request", &format!("Submitted shift swap #{}", rid));
                Ok(Json::Int(rid))
            });
        }
        {
            let eng = self.clone();
            app.rpc.register_fn("create_time_off", move |req, args| {
                let u = eng.require_user(req)?;
                let eid = u.get("id").and_then(Json::as_i64).unwrap_or(1);
                let start = args.first().and_then(Json::as_str).unwrap_or("");
                let end = args.get(1).and_then(Json::as_str).unwrap_or("");
                let ltype = args.get(2).and_then(Json::as_str).unwrap_or("pto");
                let reason = args.get(3).and_then(Json::as_str).unwrap_or("").trim();
                if start.is_empty() || end.is_empty() || reason.is_empty() {
                    return Err(RpcError::bad_request("Dates and reason are required."));
                }
                let db = eng.db.as_ref().ok_or_else(|| RpcError::internal("DB unavailable"))?;
                let (_, id) = db.execute(
                    "INSERT INTO time_off (employee_id, start_date, end_date, type, reason, status, created_at) VALUES (?,?,?,?,?,'pending',?)",
                    &[SqlValue::Int(eid), SqlValue::from(start), SqlValue::from(end), SqlValue::from(ltype), SqlValue::from(reason), SqlValue::Int(now_ts())],
                ).map_err(RpcError::internal)?;
                eng.audit(u.get("name").and_then(Json::as_str).unwrap_or("Staff"), "time_off", &format!("Requested {} ({} → {})", ltype.to_uppercase(), start, end));
                Ok(Json::Int(id))
            });
        }
        {
            let eng = self.clone();
            app.rpc.register_fn("review_swap", move |req, args| {
                let u = eng.require_manager(req)?;
                let actor = u.get("name").and_then(Json::as_str).unwrap_or("Manager");
                let id = args.first().and_then(Json::as_i64).unwrap_or(0);
                let dec = args.get(1).and_then(Json::as_str).unwrap_or("approved");
                let db = eng.db.as_ref().ok_or_else(|| RpcError::internal("DB unavailable"))?;
                if dec == "approved" {
                    if let Some(sr) = db.query_one("SELECT shift_id, target_employee_id FROM swap_requests WHERE id = ?", &[SqlValue::Int(id)]).ok().flatten() {
                        let sid = sr.get("shift_id").and_then(SqlValue::as_i64).unwrap_or(0);
                        let tid = sr.get("target_employee_id").and_then(SqlValue::as_i64);
                        if let Some(t) = tid {
                            let _ = db.execute("UPDATE shifts SET employee_id = ? WHERE id = ?", &[SqlValue::Int(t), SqlValue::Int(sid)]);
                        } else {
                            let _ = db.execute("UPDATE shifts SET employee_id = NULL, status = 'open' WHERE id = ?", &[SqlValue::Int(sid)]);
                        }
                    }
                }
                let _ = db.execute("UPDATE swap_requests SET status = ?, reviewed_by = ? WHERE id = ?", &[SqlValue::from(dec), SqlValue::from(actor), SqlValue::Int(id)]);
                eng.audit(actor, "review_swap", &format!("Marked swap #{} {}", id, dec));
                Ok(Json::Bool(true))
            });
        }
        {
            let eng = self.clone();
            app.rpc.register_fn("review_time_off", move |req, args| {
                let u = eng.require_manager(req)?;
                let actor = u.get("name").and_then(Json::as_str).unwrap_or("Manager");
                let id = args.first().and_then(Json::as_i64).unwrap_or(0);
                let dec = args.get(1).and_then(Json::as_str).unwrap_or("approved");
                let db = eng.db.as_ref().ok_or_else(|| RpcError::internal("DB unavailable"))?;
                let _ = db.execute("UPDATE time_off SET status = ?, reviewed_by = ? WHERE id = ?", &[SqlValue::from(dec), SqlValue::from(actor), SqlValue::Int(id)]);
                eng.audit(actor, "review_time_off", &format!("Marked time-off #{} {}", id, dec));
                Ok(Json::Bool(true))
            });
        }

        // Staff Directory RPCs
        {
            let eng = self.clone();
            app.rpc.register_fn("list_staff_directory", move |_, _| Ok(eng.list_staff_directory()));
        }
        {
            let eng = self.clone();
            app.rpc.register_fn("save_employee", move |req, args| {
                let u = eng.require_manager(req)?;
                let id = args.first().and_then(Json::as_i64).unwrap_or(0);
                let name = args.get(1).and_then(Json::as_str).unwrap_or("").trim();
                let email = args.get(2).and_then(Json::as_str).unwrap_or("").trim().to_lowercase();
                let did = args.get(3).and_then(Json::as_i64).unwrap_or(1);
                let role = args.get(4).and_then(Json::as_str).unwrap_or("staff");
                let title = args.get(5).and_then(Json::as_str).unwrap_or("Staff").trim();
                let rate = args.get(6).and_then(Json::as_f64).unwrap_or(30.0);
                let max_h = args.get(7).and_then(Json::as_i64).unwrap_or(40);
                let skills = args.get(8).and_then(Json::as_str).unwrap_or("");
                if name.len() < 2 || !email.contains('@') {
                    return Err(RpcError::bad_request("Valid name and email are required."));
                }
                let db = eng.db.as_ref().ok_or_else(|| RpcError::internal("DB unavailable"))?;
                if id > 0 {
                    let _ = db.execute(
                        "UPDATE employees SET name=?, email=?, department_id=?, role=?, title=?, hourly_rate=?, max_hours_week=?, skills=? WHERE id=?",
                        &[SqlValue::from(name), SqlValue::from(email.as_str()), SqlValue::Int(did), SqlValue::from(role), SqlValue::from(title), SqlValue::Float(rate), SqlValue::Int(max_h), SqlValue::from(skills), SqlValue::Int(id)],
                    );
                } else {
                    let pw = hash_password("demo1234", 10_000).unwrap_or_else(|_| "demo1234".into());
                    db.execute(
                        "INSERT INTO employees (department_id, name, email, password_hash, role, title, hourly_rate, max_hours_week, skills, active) VALUES (?,?,?,?,?,?,?,?,?,1)",
                        &[SqlValue::Int(did), SqlValue::from(name), SqlValue::from(email.as_str()), SqlValue::from(pw.as_str()), SqlValue::from(role), SqlValue::from(title), SqlValue::Float(rate), SqlValue::Int(max_h), SqlValue::from(skills)],
                    ).map_err(|_| RpcError::new(409, "An employee with that email already exists."))?;
                }
                eng.audit(u.get("name").and_then(Json::as_str).unwrap_or("Manager"), "save_employee", &format!("Saved employee {}", name));
                Ok(Json::Bool(true))
            });
        }
        {
            let eng = self.clone();
            app.rpc.register_fn("toggle_employee_active", move |req, args| {
                let u = eng.require_manager(req)?;
                let id = args.first().and_then(Json::as_i64).unwrap_or(0);
                let db = eng.db.as_ref().ok_or_else(|| RpcError::internal("DB unavailable"))?;
                let cur = db.scalar_int("SELECT active FROM employees WHERE id = ?", &[SqlValue::Int(id)]).unwrap_or(1);
                let next = if cur == 0 { 1 } else { 0 };
                let _ = db.execute("UPDATE employees SET active = ? WHERE id = ?", &[SqlValue::Int(next), SqlValue::Int(id)]);
                eng.audit(u.get("name").and_then(Json::as_str).unwrap_or("Manager"), "toggle_emp", &format!("Set employee #{} active={}", id, next));
                Ok(Json::Bool(next == 1))
            });
        }

        // Analytics & Queue Job RPCs
        {
            let eng = self.clone();
            app.rpc.register_fn("get_analytics", move |req, args| {
                let w = args.first().and_then(Json::as_str).unwrap_or("");
                let owner = eng.resolve_user(req).and_then(|u| u.get("email").and_then(Json::as_str).map(String::from)).unwrap_or_else(|| "elena@shiftgrid.io".into());
                Ok(eng.get_analytics(w, &owner))
            });
        }
        {
            let eng = self.clone();
            app.rpc.register_fn("dispatch_auto_schedule", move |req, args| {
                let u = eng.require_manager(req)?;
                let w = args.first().and_then(Json::as_str).unwrap_or("");
                let owner = u.get("email").and_then(Json::as_str).unwrap_or("elena@shiftgrid.io");
                let actor = u.get("name").and_then(Json::as_str).unwrap_or("Manager");
                let jid = eng
                    .queue
                    .dispatch(
                        "roster:auto_schedule",
                        Json::from_pairs([("week", Json::from(w)), ("actor", Json::from(actor))]),
                        DispatchOptions { owner_id: Some(owner.into()), ..Default::default() },
                    )
                    .map_err(RpcError::internal)?;
                Ok(Json::from_pairs([("jobId", Json::Int(jid))]))
            });
        }
        {
            let eng = self.clone();
            app.rpc.register_fn("dispatch_payroll_export", move |req, args| {
                let u = eng.require_manager(req)?;
                let w = args.first().and_then(Json::as_str).unwrap_or("");
                let owner = u.get("email").and_then(Json::as_str).unwrap_or("elena@shiftgrid.io");
                let actor = u.get("name").and_then(Json::as_str).unwrap_or("Manager");
                let jid = eng
                    .queue
                    .dispatch(
                        "roster:payroll_export",
                        Json::from_pairs([("week", Json::from(w)), ("actor", Json::from(actor))]),
                        DispatchOptions { owner_id: Some(owner.into()), ..Default::default() },
                    )
                    .map_err(RpcError::internal)?;
                Ok(Json::from_pairs([("jobId", Json::Int(jid))]))
            });
        }
        {
            let eng = self.clone();
            app.rpc.register_fn("process_queued_jobs", move |_, args| {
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
                let job = eng.queue.progress_for_owner(jid, owner.as_deref()).ok_or_else(|| RpcError::not_found("Job not found."))?;
                Ok(Json::from_pairs([
                    ("id", Json::Int(job.id)),
                    ("name", Json::from(job.name.as_str())),
                    ("status", Json::from(job.status.as_str())),
                    ("progress", Json::Int(job.progress_pct as i64)),
                    ("message", Json::from(job.progress_msg.as_str())),
                    ("error", Json::from(job.last_error.as_deref().unwrap_or(""))),
                    ("result", job.result.clone().unwrap_or_else(Json::object)),
                ]))
            });
        }

        // REST Endpoints
        {
            let eng = self.clone();
            app.get("/api/health", move |_| {
                let staff = eng.db.as_ref().and_then(|d| d.scalar_int("SELECT COUNT(*) FROM employees", &[]).ok()).unwrap_or(0);
                let shifts = eng.db.as_ref().and_then(|d| d.scalar_int("SELECT COUNT(*) FROM shifts", &[]).ok()).unwrap_or(0);
                Response::json(200, &Json::from_pairs([("ok", Json::Bool(true)), ("app", Json::from("ShiftGrid")), ("employees", Json::Int(staff)), ("shifts", Json::Int(shifts))]))
            });
        }
        {
            let eng = self.clone();
            app.get("/api/holidays", move |req| {
                let yr: i32 = req.query.get("year").and_then(|s| s.parse().ok()).unwrap_or(2026);
                let c = req.query.get("country").map(String::as_str).unwrap_or("US");
                Response::json(200, &eng.holidays_for(yr, c))
            });
        }
        {
            let eng = self.clone();
            app.get("/api/roster/forecast", move |req| {
                let w = req.query.get("week").map(String::as_str).unwrap_or("");
                Response::json(200, &eng.forecast_json(w))
            });
        }
        {
            let eng = self.clone();
            app.get("/api/payroll/{jobId}/download", move |req| {
                let jid: i64 = req.params.get("jobId").and_then(|s| s.parse().ok()).unwrap_or(0);
                let Some(job) = eng.queue.progress_for_owner(jid, None) else {
                    return Response::json(404, &Json::from_pairs([("error", Json::from("Payroll export not found."))]));
                };
                let sp = job.result.as_ref().and_then(|r| r.get("storagePath")).and_then(Json::as_str).unwrap_or("");
                let Ok(Some(bytes)) = eng.storage.get(sp) else {
                    return Response::json(404, &Json::from_pairs([("error", Json::from("CSV missing."))]));
                };
                let mut r = Response::bytes(200, "text/csv; charset=utf-8", bytes);
                let _ = r.set_header("Content-Disposition", &format!("attachment; filename=\"shiftgrid_payroll_{}.csv\"", jid));
                let _ = r.set_header("Cache-Control", "no-store");
                r
            });
        }

        // Admin Console Panels
        admin.register_group(AdminGroupMeta { name: "ShiftGrid".into(), icon: "stats".into(), order: 1, description: "Roster KPIs, staff directory, and pending approvals".into() });
        {
            let eng = self.clone();
            admin.register(AdminItem {
                id: "sg_kpis".into(), group: "ShiftGrid".into(), panel_type: AdminPanelType::Stats,
                title: "Weekly Roster Overview".into(), description: "Live shift counts and labor cost".into(),
                icon: "stats".into(), order: 1, columns: vec![], confirm: None, danger: false, ability: None,
                submit_label: String::new(), auto_load: true, kind: "admin_rpc".into(), method: "POST".into(),
                path: None, fn_name: "sg_kpis".into(), source: "roster".into(),
                handler: Arc::new(move |_, _| {
                    let r = eng.list_week_roster("");
                    let s = r.get("summary").cloned().unwrap_or_else(Json::object);
                    Ok(Json::Array(vec![
                        Json::from_pairs([("label", Json::from("Assigned Shifts")), ("value", s.get("assigned").cloned().unwrap_or(Json::Int(0)))]),
                        Json::from_pairs([("label", Json::from("Open Shifts")), ("value", s.get("open").cloned().unwrap_or(Json::Int(0)))]),
                        Json::from_pairs([("label", Json::from("Scheduled Hours")), ("value", s.get("hours").cloned().unwrap_or(Json::Int(0)))]),
                        Json::from_pairs([("label", Json::from("Pending Requests")), ("value", Json::Int(eng.pending_approvals_count()))]),
                    ]))
                }),
            });
        }
        {
            let eng = self.clone();
            admin.register(AdminItem {
                id: "sg_staff".into(), group: "ShiftGrid".into(), panel_type: AdminPanelType::Table,
                title: "Staff Directory".into(), description: "All active and inactive hospital staff".into(),
                icon: "table".into(), order: 2, columns: vec!["name".into(), "dept_code".into(), "role".into(), "title".into(), "hourly_rate".into()],
                confirm: None, danger: false, ability: None, submit_label: String::new(), auto_load: true,
                kind: "admin_rpc".into(), method: "POST".into(), path: None, fn_name: "sg_staff".into(), source: "roster".into(),
                handler: Arc::new(move |_, _| {
                    let dir = eng.list_staff_directory();
                    Ok(dir.get("employees").cloned().unwrap_or_else(Json::array))
                }),
            });
        }
    }
}

fn parse_hm(t: &str) -> i64 {
    let mut parts = t.trim().split(':');
    let h: i64 = parts.next().and_then(|s| s.parse().ok()).unwrap_or(7);
    let m: i64 = parts.next().and_then(|s| s.parse().ok()).unwrap_or(0);
    h * 60 + m
}

fn shift_interval_mins(start: &str, end: &str) -> (i64, i64) {
    let s = parse_hm(start);
    let mut e = parse_hm(end);
    if e <= s {
        e += 1440;
    }
    (s, e)
}

fn paid_hours(start: &str, end: &str, break_mins: i64) -> f64 {
    let (s, e) = shift_interval_mins(start, end);
    let mins = (e - s - break_mins).max(0);
    round1(mins as f64 / 60.0)
}

fn round1(v: f64) -> f64 {
    (v * 10.0).round() / 10.0
}

fn row_to_json_obj(row: &BTreeMap<String, SqlValue>) -> Json {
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
