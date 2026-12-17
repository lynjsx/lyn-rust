//! Users come from a cookie here.
use lyn::queue::{DispatchOptions, Queue};
use lyn::{Json, Setup};

pub fn setup(s: &mut Setup) -> Result<(), String> {
    s.user(|req| req.cookie("who").map(str::to_string));

    // The jobs of a user are for that user to follow
    let q = Queue::memory();
    s.live.channel("job.*", q.job_guard());
    q.dispatch("export", Json::Null, DispatchOptions { owner_id: Some("ann".into()), ..Default::default() })?;
    s.queue = Some(q);

    // A rule of the app's own for a channel that a component names
    s.live.channel("payroll", |req, _| req.user_id.as_deref() == Some("ann"));
    Ok(())
}
