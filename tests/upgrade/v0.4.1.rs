//! Makes a database as an app of Lyn Rust v0.4.1 has it, with everything in it that the next versions must still read.
//! Run it in a checkout of v0.4.1 as an example: `cargo run --example old_db -- old.sqlite`.
use lyn::auth::{AuthManager, Permissions};
use lyn::db::{Connection, Migrator};
use lyn::live::LiveHub;
use lyn::queue::{DispatchOptions, Queue};
use lyn::cache::DatabaseCache;
use lyn::{Json, Response};

fn main() {
    let db = Connection::open_sqlite(&std::env::args().nth(1).unwrap(), true).unwrap();
    let dir = std::env::temp_dir().join("old-migrations");
    std::fs::create_dir_all(&dir).unwrap();
    std::fs::write(dir.join("001_cups.sql"), "CREATE TABLE cups (id INTEGER PRIMARY KEY AUTOINCREMENT, colour TEXT NOT NULL);\nINSERT INTO cups (colour) VALUES ('blue');\n-- down\nDROP TABLE cups;\n").unwrap();
    Migrator::from_dir(&dir).unwrap().migrate(&db).unwrap();
    let mut auth = AuthManager::with_database("0123456789abcdef0123456789abcdef", false, &db).unwrap();
    auth.password_rounds = 10_000;
    let perms = Permissions::new();
    perms.attach_db(db.clone()).unwrap();
    let auth = auth.with_permissions(perms.clone());
    let ann = auth.sign_up("ann@example.com", "Ann", "correct horse").unwrap();
    let bob = auth.sign_up("bob@example.com", "Bob", "battery staple").unwrap();
    let gone = perms.create_role("Gone", "gone", "").unwrap();
    perms.delete_role(gone.id).unwrap();
    let admin = perms.create_role("Administrator", "admin", "Full access").unwrap();
    perms.set_role_permissions(admin.id, vec!["*".into()]).unwrap();
    perms.assign_role_to_user(&ann.id, admin.id).unwrap();
    let clerk = perms.create_role("Clerk", "clerk", "").unwrap();
    perms.set_role_permissions(clerk.id, vec!["cups.view".into()]).unwrap();
    let g = perms.create_user_group("Night Shift", "night-shift", "").unwrap();
    perms.set_group_roles(g.id, &[clerk.id]).unwrap();
    perms.set_group_members(g.id, &[bob.id.clone()]).unwrap();
    let mut res = Response::text(200, "");
    auth.login(&ann.id, false, &mut res).unwrap();
    println!("{}", res.header("Set-Cookie").unwrap());
    let q = Queue::with_sqlite(db.clone()).unwrap();
    q.register("breaks", |_, _| Err("password=hunter2 is wrong at redis://app:hunter2@cache.test".into()));
    q.dispatch("breaks", Json::Null, DispatchOptions { queue: "old".into(), max_attempts: 1, ..Default::default() }).unwrap();
    q.work("old", 5);
    q.dispatch("wash", Json::parse(r#"{"cup": 1, "to": "é"}"#).unwrap(), DispatchOptions { owner_id: Some(ann.id.clone()), ..Default::default() }).unwrap();
    let hub = LiveHub::new();
    hub.use_database(&db).unwrap();
    for n in 1..=3 { hub.publish("cups", Json::Int(n)); }
    let _ = DatabaseCache::new(db.clone()).map(|c| c.put("greeting", "hello", None).unwrap());
}
