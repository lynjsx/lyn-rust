//! Opens BayaniCoop's database, and says who is who.
use std::sync::OnceLock;

use lyn::admin::{AdminGroupMeta, ConsoleUser};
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
    // The members that a new database starts with share a password that everybody can read in this repository. In production it
    // opens nothing, but with DEMO_LOGIN=on: for a public demo with nothing real in it
    let samples = !s.production || s.env.get("DEMO_LOGIN").as_deref() == Some("on");
    let store = Store::open(db, s.live.clone(), session, samples)?;
    let store = STORE.get_or_init(|| store);

    // Members are known by their email, once they are members: an application that waits is nobody yet
    s.user(|req| Some(store.resolve_member(req).filter(|m| m["status"].as_str() == Some("active"))?["email"].as_str()?.to_string()));
    // (for Studio's Account Impersonation and the Console's Access Control)
    s.users(|| {
        let text = |u: &Json, k: &str| u[k].as_str().unwrap_or("").to_string();
        store.accounts().iter().map(|u| ConsoleUser { id: text(u, "email"), name: text(u, "name"), email: text(u, "email") }).collect()
    });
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
