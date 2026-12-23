//! Something in every section of Studio and the Admin Console: what they show of it is run by the cases of `tests/js`
//! (`tests/pages.rs`). The names are those of lyn-php's fixture.
use std::sync::OnceLock;

use lyn::admin::{AdminGroupMeta, AdminItem};
use lyn::cache::Cache;
use lyn::live::LiveHub;
use lyn::mail::{Mailer, Message};
use lyn::queue::{DispatchOptions, Queue};
use lyn::{Json, Setup};

pub struct Parts {
    pub cache: Cache,
    pub live: LiveHub,
    pub queue: Queue,
}
static PARTS: OnceLock<Parts> = OnceLock::new();

pub fn parts() -> &'static Parts {
    PARTS.get().expect("setup() makes them")
}

pub fn work() -> Result<(), String> {
    let (p, once) = (parts(), || DispatchOptions { max_attempts: 1, ..Default::default() });
    p.queue.dispatch("fails", Json::parse(r#"{"n":1}"#).unwrap(), once())?;
    p.queue.dispatch("counts", Json::parse(r#"{"n":2}"#).unwrap(), once())?;
    p.queue.dispatch("waits", Json::parse(r#"{"n":3}"#).unwrap(), DispatchOptions { delay_secs: 3600, ..once() })?;
    p.cache.put("cards.all", "[1,2]", Some(60))?;
    p.cache.put("cards.kept", "[1]", None)
}

pub fn tell() -> Result<(), String> {
    let p = parts();
    p.live.publish("orders", Json::parse(r#"{"id":1,"note":"</script>"}"#).unwrap());
    p.live.publish("job:17", Json::from("finished"));
    let mut m = Message::new("Shop <shop@example.com>", "Ann <ann@example.com>", "Your order")
        .text("It is on its way: https://shop.example/reset?token=abc")
        .html("<h1>Hello</h1><p><a href=\"https://shop.example/reset?token=abc\">Choose a new password</a></p>")
        .attach("invoice.pdf", "application/pdf", vec![0; 900]);
    m.to.push("bob@example.com".into());
    m.cc = vec!["cy@example.com".into()];
    m.bcc = vec!["di@example.com".into()];
    m.reply_to = Some("Desk <desk@example.com>".into());
    Mailer::log_to("storage/mail.log").send(&m)?;
    let _ = Mailer::smtp("127.0.0.1", 1, None, None, false).send(&Message::new("shop@example.com", "eve@example.com", "").text("Hi"));
    Ok(())
}

pub fn setup(s: &mut Setup) -> Result<(), String> {
    let db = s.open_db()?;
    s.migrate()?;
    let mut auth = s.open_auth()?;
    auth.password_rounds = 10_000;
    s.permissions.attach_db(db)?;
    if auth.list_users().is_empty() {
        for (id, name, role) in [("1", "Ada", "admin"), ("2", "Bob", "editor"), ("3", "Cy", "viewer")] {
            auth.create_user_with_password(id, &format!("{}@example.com", name.to_lowercase()), name, "a cup of coffee", vec![role.into()])?;
        }
    }
    let queue = s.open_queue()?;
    queue.register("fails", |_, _| Err("No paper".into()));
    queue.register("counts", |job, _| {
        job.progress(50, "Half", None);
        Ok(Json::Null)
    });
    let cache = Cache::file("storage/cache")?;
    s.cache = Some(cache.clone());
    s.live.channel("orders", |_, _| true);
    s.live.channel("orders:*", |_, _| true);
    let _ = PARTS.set(Parts { cache, live: s.live.clone(), queue });

    s.schedule.call("clean-up", "0 3 * * *", true, || Ok(()))?;
    s.schedule.call("report", "0 0 31 2 *", false, || Err("No space left".into()))?;
    s.schedule.daily_at("odd", 24, 0, || Ok(())); // (24 is no hour: it is there with that problem)
    s.middleware_everywhere(|req, next| next(req));
    s.context("cart", |_| 0i64);
    s.admin.register_group(AdminGroupMeta { name: "Cards".into(), icon: "tasks".into(), order: 1, description: "Every card".into() });
    s.admin.register(AdminItem { title: "Rebuild the index".into(), group: "Maintenance".into(), ..AdminItem::new("rebuild", "action", |_, _| Ok(Json::parse(r#"{"ok":true}"#).unwrap())) });
    Ok(())
}
