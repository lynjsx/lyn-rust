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

    // Defense in depth against a missed output-encoding: a restrictive CSP on every page.
    // Island/handler scripts are inline, so script-src needs 'unsafe-inline'.
    s.app.with_security_headers(lyn::http::SecurityHeaders::default().with_override(
        "Content-Security-Policy",
        "default-src 'self'; script-src 'self' 'unsafe-inline'; style-src 'self' 'unsafe-inline'; img-src 'self' data: blob:; font-src 'self' data:; object-src 'none'; base-uri 'self'; frame-ancestors 'self'",
    ));

    let role = s.permissions.create_role("Administrator", "admin", "Everything")?;
    s.permissions.set_role_permissions(role.id, vec!["*".into()])?;
    s.permissions.assign_role_to_user("admin@localhost", role.id)
}
