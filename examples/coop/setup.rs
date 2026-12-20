//! Opens BayaniCoop's database, and says who is who.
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
    let session = Session::new("bayanicoop_session", s.env, s.production)?;
    let store = Store::open(db, s.live.clone(), session)?;
    let store = STORE.get_or_init(|| store);

    // Defense in depth against a missed output-encoding: a restrictive CSP on every page.
    // Island/handler scripts are inline, so script-src needs 'unsafe-inline'.
    s.app.with_security_headers(lyn::http::SecurityHeaders::default().with_override(
        "Content-Security-Policy",
        "default-src 'self'; script-src 'self' 'unsafe-inline'; style-src 'self' 'unsafe-inline'; img-src 'self' data: blob:; font-src 'self' data:; object-src 'none'; base-uri 'self'; frame-ancestors 'self'",
    ));

    // Members are known by their email, once they are members: an application that waits is nobody yet
    s.user(|req| Some(store.resolve_member(req).filter(|m| m["status"].as_str() == Some("active"))?["email"].as_str()?.to_string()));
    if s.production {
        s.admins(|req| store.resolve_member(req).is_some_and(|u| u["is_director"].as_bool() == Some(true)));
    }
    s.admin.register_group(AdminGroupMeta { name: "BayaniCoop".into(), icon: "stats".into(), order: 1, description: "Treasury and members".into() });
    Ok(())
}

/// A value of the store as the type the pages work with. What doesn't fit is a mistake in this app.
pub fn typed<T: lyn::rt::FromJson>(v: Json) -> T {
    T::from_json(&v).unwrap_or_else(|e| panic!("{}: {e}", std::any::type_name::<T>()))
}
