//! Opens ShiftGrid's database, its queue and its files, and says who is who.
use std::sync::OnceLock;

use lyn::admin::AdminGroupMeta;
use lyn::{Json, Setup};

pub mod session;
pub mod store;

use session::Session;
use store::Store;

static STORE: OnceLock<Store> = OnceLock::new();

/// The app's data, for its server functions.
pub fn store() -> &'static Store {
    STORE.get().expect("setup() opens it")
}

pub fn setup(s: &mut Setup) -> Result<(), String> {
    let db = s.open_db()?;
    s.migrate()?;
    let queue = s.open_queue()?;
    let session = Session::new("shiftgrid_session", s.env, s.production)?;
    let store = Store::open(db, s.dir(), s.live.clone(), queue, session)?;
    let store = STORE.get_or_init(|| store);

    // Defense in depth against a missed output-encoding: a restrictive CSP on every page.
    // Island/handler scripts are inline, so script-src needs 'unsafe-inline'.
    s.app.with_security_headers(lyn::http::SecurityHeaders::default().with_override(
        "Content-Security-Policy",
        "default-src 'self'; script-src 'self' 'unsafe-inline'; style-src 'self' 'unsafe-inline'; img-src 'self' data: blob:; font-src 'self' data:; object-src 'none'; base-uri 'self'; frame-ancestors 'self'",
    ));

    // Users are known by their email, also to the queue (who a job belongs to)
    s.user(|req| Some(store.resolve_user(req)?["email"].as_str()?.to_string()));
    if s.production {
        s.admins(|req| store.resolve_user(req).is_some_and(|u| u["role"].as_str() == Some("manager")));
    }
    s.admin.register_group(AdminGroupMeta { name: "ShiftGrid".into(), icon: "stats".into(), order: 1, description: "Hospital shift roster and staffing".into() });
    Ok(())
}

/// A value of the store as the type the pages work with. What doesn't fit is a mistake in this app.
pub fn typed<T: lyn::rt::FromJson>(v: Json) -> T {
    T::from_json(&v).unwrap_or_else(|e| panic!("{}: {e}", std::any::type_name::<T>()))
}
