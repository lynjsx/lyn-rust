//! Opens the database and says who may do what. Without `s.user(...)`, whoever the Admin Console lets in is the one user:
//! `admin@localhost`, on this computer.
use std::sync::OnceLock;

use lyn::db::Connection;
use lyn::Setup;

static DB: OnceLock<Connection> = OnceLock::new();

/// The database, for the server functions: `crate::bootstrap::db()`.
pub fn db() -> &'static Connection {
    DB.get().expect("setup() opens it")
}

pub fn setup(s: &mut Setup) -> Result<(), String> {
    let db = s.open_db()?;
    s.migrate()?;
    DB.set(db).ok();

    let role = s.permissions.create_role("Administrator", "admin", "Everything")?;
    s.permissions.set_role_permissions(role.id, vec!["*".into()])?;
    s.permissions.assign_role_to_user("admin@localhost", role.id)
}
