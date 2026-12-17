//! The app's own setup: who is signed in comes from a cookie here.
use std::sync::OnceLock;

use lyn::db::{Connection, SqlValue};
use lyn::{Json, Setup};

static DB: OnceLock<Connection> = OnceLock::new();

/// The app's database, for its server functions: `crate::bootstrap::db()`.
pub fn db() -> &'static Connection {
    DB.get().expect("setup() opens it")
}

pub fn setup(s: &mut Setup) -> Result<(), String> {
    s.user(|req| req.cookie("who").map(str::to_string));
    s.permissions.define("notes.read", "Read notes", "Notes", "", "setup.rs");
    let role = s.permissions.create_role("Reader", "reader", "")?;
    s.permissions.set_role_permissions(role.id, vec!["notes.read".into()])?;
    s.permissions.assign_role_to_user("ann", role.id)?;
    // An app whose own users include its admins
    if s.env.get("BOSS").is_some() {
        s.admins(|req| req.cookie("who") == Some("boss"));
    }

    // (there is none in a build without SQLite)
    let Ok(db) = s.open_db() else { return Ok(()) };
    let db = DB.get_or_init(|| db);
    s.migrate()?;
    let queue = s.open_queue()?;
    queue.register("mark", |_, args| {
        let page = args["page"].as_str().unwrap_or("").to_string();
        let (n, _) = db.execute("UPDATE visits SET marked = 1 WHERE page = ?", &[SqlValue::from(page)])?;
        Ok(Json::Int(n as i64))
    });
    s.schedule.every_minute("tidy", move || db.execute("DELETE FROM visits WHERE marked = 1", &[]).map(|_| ()));
    Ok(())
}
