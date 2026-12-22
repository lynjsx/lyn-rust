//! Accounts, a queue, a cache, middlewares and permissions, for Studio and the Admin Console to show (`tests/parity.rs`).
use std::sync::OnceLock;

use lyn::admin::AdminItem;
use lyn::cache::Cache;
use lyn::db::Connection;
use lyn::queue::{DispatchOptions, Queue};
use lyn::{Json, Response, Setup};

static DB: OnceLock<Connection> = OnceLock::new();
static CACHE: OnceLock<Cache> = OnceLock::new();

pub fn db() -> &'static Connection {
    DB.get().expect("setup() opens it")
}
pub fn cache() -> &'static Cache {
    CACHE.get().expect("setup() makes it")
}

pub fn setup(s: &mut Setup) -> Result<(), String> {
    let db = s.open_db()?;
    s.migrate()?;
    let mut auth = s.open_auth()?;
    auth.password_rounds = 10_000;
    s.permissions.attach_db(db.clone())?;
    if auth.list_users().is_empty() {
        auth.create_user_with_password("1", "ada@example.com", "Ada", "analytical engine", vec!["admin".into()])?;
        auth.create_user_with_password("2", "bob@example.com", "Bob", "a cup of coffee", vec!["member".into()])?;
        auth.create_user_with_password("3", "eve@example.com", "Eve", "a cup of coffee", vec!["member".into()])?;
        let role = s.permissions.create_role("Administrator", "admin", "")?;
        s.permissions.set_role_permissions(role.id, vec!["*".into()])?;
        s.permissions.assign_role_to_user("1", role.id)?;
    }
    if s.env.get("ABILITY").is_some() {
        s.admin_ability("console.open");
    }
    s.admin.auto_discover(s.env.get("ONLY_MARKED").is_none());
    let _ = DB.set(db.clone());

    let q = Queue::with_sqlite(db)?;
    q.register("print", |job, payload| match payload["copies"].as_i64() {
        Some(n) if n > 0 => {
            job.progress(100, "Printed", None);
            Ok(Json::Null)
        }
        _ => Err("No paper".into()),
    });
    q.dispatch("print", Json::from_pairs([("copies", Json::Int(2))]), DispatchOptions::default())?;
    q.dispatch("print", Json::from_pairs([("copies", Json::Int(0))]), DispatchOptions { queue: "slow".into(), max_attempts: 1, ..Default::default() })?;
    s.queue = Some(q);
    let c = Cache::memory(100);
    s.cache = Some(c.clone());
    let _ = CACHE.set(c);

    s.middleware_everywhere(|req, next| next(req));
    s.middleware("stamp", |req, next| {
        let mut res = next(req);
        let _ = res.set_header("X-Stamp", "yes");
        res
    });
    s.admin.register(AdminItem { title: "Ping".into(), group: "Tools".into(), ..AdminItem::new("ping", "action", |_, _| Ok(Json::from("pong"))) });
    Ok(())
}
