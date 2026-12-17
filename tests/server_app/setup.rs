//! Users come from a cookie here.
use lyn::queue::{DispatchOptions, Queue};
use lyn::{Json, Setup};

pub fn setup(s: &mut Setup) -> Result<(), String> {
    if s.env.get("ROLES").as_deref() == Some("database") {
        return s.permissions.attach_db(lyn::db::Connection::open_memory()?);
    }
    s.user(|req| req.cookie("who").map(str::to_string));

    // Three ways to say who may use the Admin Console, for the tests
    let role = s.permissions.create_role("Office", "office", "")?;
    s.permissions.set_role_permissions(role.id, vec!["console.open".into(), "orders.see".into()])?;
    s.permissions.assign_role_to_user("ann", role.id)?;
    match s.env.get("CONSOLE").as_deref() {
        Some("guard") => s.admins(|req| req.cookie("who") == Some("ann")),
        Some("ability") => s.admin_ability("console.open"),
        Some("login") => s.admin_login(|name, password| (name == "ann" && password == "tea").then(|| name.to_string())),
        Some("accounts") => {
            // Accounts of the app are not accounts of the Console
            let auth = lyn::auth::AuthManager::new("0123456789abcdef0123456789abcdef", s.production)?;
            auth.create_user_with_password("bob", "bob@example.com", "Bob", "coffee", vec![])?;
            s.admin.attach_auth(auth, s.permissions.clone());
            s.admins(|req| req.cookie("who") == Some("ann"));
        }
        _ => {}
    }

    // The jobs of a user are for that user to follow
    let q = Queue::memory();
    s.live.channel("job.*", q.job_guard());
    q.dispatch("export", Json::Null, DispatchOptions { owner_id: Some("ann".into()), ..Default::default() })?;
    s.queue = Some(q);

    // A rule of the app's own for a channel that a component names
    s.live.channel("payroll", |req, _| req.user_id.as_deref() == Some("ann"));
    Ok(())
}
