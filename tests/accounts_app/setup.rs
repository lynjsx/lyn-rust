//! Users and sessions in the app's database, middlewares, and contexts.
use std::sync::OnceLock;

use lyn::auth::AuthManager;
use lyn::db::{Connection, ModelRepo, Schema};
use lyn::{Response, Setup};

static DB: OnceLock<Connection> = OnceLock::new();
static AUTH: OnceLock<AuthManager> = OnceLock::new();

pub fn db() -> &'static Connection {
    DB.get().expect("setup() opens it")
}
pub fn auth() -> &'static AuthManager {
    AUTH.get().expect("setup() makes it")
}
pub fn notes() -> ModelRepo {
    let users = ModelRepo::new("users").hidden(&["password_hash"]);
    ModelRepo::new("notes").fillable(&["title"]).belongs_to("user", &users, "user_id")
}

pub fn setup(s: &mut Setup) -> Result<(), String> {
    let db = s.open_db()?;
    let mut auth = s.open_auth()?;
    auth.password_rounds = 10_000;
    Schema::create(&db, "notes", |t| {
        t.id();
        t.foreign_id("user_id", "users").on_delete("cascade");
        t.varchar("title", 40);
        Ok(())
    })?;
    let _ = DB.set(db);
    let _ = AUTH.set(auth);

    // The user is known here, and is who the guards let in
    s.middleware("team", |req, next| match req.user_id.as_deref() {
        Some("1") => next(req),
        _ => Response::json_raw(403, r#"{"error":"Only for the team"}"#),
    });
    s.middleware("stamp", |req, next| {
        req.params.insert("stamp".into(), "stamped".into());
        let mut res = next(req);
        let _ = res.set_header("X-Stamp", "yes");
        res
    });
    s.middleware("breaks", |_, _| panic!("a middleware of the app"));
    s.middleware_everywhere(|req, next| {
        if req.header("x-closed").is_some() { Response::text(503, "Closed for today") } else { next(req) }
    });

    s.context("theme", |req| req.cookie("theme").unwrap_or("light").to_string());
    s.server_context("plan", |req| if req.user_id.is_some() { "the pro plan" } else { "the free plan" });
    if s.env.get("MISSING").is_some() {
        s.middleware_everywhere(|req, next| next(req));
    }
    Ok(())
}
