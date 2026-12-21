//! Opens SprintFlow's database, its queue and its files, and says who is who and who may do what.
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
    let session = Session::new("sprintflow_session", s.env, s.production)?;
    let store = Store::open(db, s.dir(), s.live.clone(), queue, session)?;
    let store = STORE.get_or_init(|| store);

    // Defense in depth against a missed output-encoding: a restrictive CSP on every page.
    // Island/handler scripts are inline, so script-src needs 'unsafe-inline'.
    s.app.with_security_headers(lyn::http::SecurityHeaders::default().with_override(
        "Content-Security-Policy",
        "default-src 'self'; script-src 'self' 'unsafe-inline'; style-src 'self' 'unsafe-inline'; img-src 'self' data: blob:; font-src 'self' data:; object-src 'none'; base-uri 'self'; frame-ancestors 'self'",
    ));

    // Users are known by their email, also to the queue (who a job belongs to) and to the roles below
    s.user(|req| Some(store.resolve_user(req)?["email"].as_str()?.to_string()));
    if s.production {
        s.admins(|req| store.resolve_user(req).is_some_and(|u| u["role"].as_str() == Some("admin")));
    }
    for (name, slug, about, may, who) in [
        ("Workspace Admin", "sf_admin", "Full SprintFlow access", vec!["*"], vec!["maya"]),
        ("Engineering Lead", "sf_lead", "Manage boards, sprints, tasks, and insights", vec!["tasks.*", "insights.*", "sprints.*"], vec!["jordan", "aisha"]),
        ("Team Member", "sf_member", "Create & edit assigned tasks", vec!["tasks.create", "tasks.edit", "insights.view"], vec!["lucas", "nadia", "rafael"]),
    ] {
        let role = s.permissions.create_role(name, slug, about)?;
        s.permissions.set_role_permissions(role.id, may.into_iter().map(String::from).collect())?;
        for w in who {
            s.permissions.assign_role_to_user(&format!("{w}@sprintflow.io"), role.id)?;
        }
    }

    for (order, name, icon, description) in [
        (1, "Dashboard", "stats", "Workspace health, WIP status, and column distribution"),
        (2, "Users & Team", "users", "Workspace members, roles, and bulk CSV import"),
        (3, "Board & Tasks", "table", "Browse tasks and bulk import CSV"),
    ] {
        s.admin.register_group(AdminGroupMeta { name: name.into(), icon: icon.into(), order, description: description.into() });
    }

    for (name, cron, _) in store::TASKS {
        s.schedule.call(name, cron, true, || store.run_task(name))?;
    }
    Ok(())
}

/// A value of the store as the type the pages work with. What doesn't fit is a mistake in this app.
pub fn typed<T: lyn::rt::FromJson>(v: Json) -> T {
    T::from_json(&v).unwrap_or_else(|e| panic!("{}: {e}", std::any::type_name::<T>()))
}
