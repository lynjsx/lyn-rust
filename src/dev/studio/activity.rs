//! Studio's Activity pages: live events, scheduled tasks and sent mail.

use super::{answer, no, ok, Answer, Refused, Studio};
use crate::dev::activity::hundredths;
use crate::dev::{mask, taskruns};
use crate::http::fields::Fields;
use crate::http::middleware::now_unix;
use crate::http::request::Request;
use crate::json::{Json, MAX_JSON_DEPTH};
use crate::live::{is_pattern, LiveHub};

/// How much of an event's payload is shown, and how much one can have that Studio sends.
const SHOWN: usize = 8 * 1024;
const SENT: usize = 64 * 1024;

fn scope(shared: bool) -> Json {
    Json::from(if shared { "shared" } else { "process" })
}

fn unknown() -> Refused {
    no(404, "Unknown studio endpoint")
}

fn text(t: Option<&str>) -> Json {
    t.map_or(Json::Null, Json::from)
}

impl Studio {
    fn hub(&self) -> Result<&LiveHub, Refused> {
        self.live.as_ref().ok_or_else(unknown)
    }

    pub(super) fn live_hub(&self) -> Answer {
        let found = self.hub()?.listing();
        let channels = found.channels.iter().map(|c| Json::from_pairs([("name", Json::from(c.as_str())), ("pattern", Json::Bool(is_pattern(c))), ("subscribers", Json::Null)]));
        let events = found.events.map(|all| {
            Json::Array(all.iter().map(|(id, channel, payload)| {
                Json::from_pairs([
                    ("id", Json::Int(*id)), ("channel", Json::from(channel.as_str())), ("event", Json::Null),
                    ("payload", Json::from(mask::start(payload, SHOWN).0.into_owned())), ("createdAt", Json::Null),
                ])
            }).collect())
        });
        ok([
            ("transport", Json::from(found.transport)),
            ("scope", scope(found.shared)),
            ("history", Json::from("all")),
            ("payloads", Json::Bool(true)),
            ("error", found.error.map_or(Json::Null, |e| Json::from(mask::message(&e)))),
            ("channels", Json::Array(channels.collect())),
            ("events", events.unwrap_or(Json::Null)),
        ])
    }

    pub(super) fn live_send(&self, body: &Fields) -> Answer {
        let hub = self.hub()?;
        let (channel, payload) = (body.text("channel")?, body.raw("payload")?);
        if channel.is_empty() {
            return Err(no(400, "A channel is required"));
        }
        if payload.len() > SENT {
            return Err(no(422, "\"payload\" is longer than 64 KiB"));
        }
        let payload = match payload.trim() {
            "" => Json::Null,
            // (in Redis it is inside an object, which has a level of its own)
            t => Json::parse_with_depth(t, MAX_JSON_DEPTH - 1).ok().filter(is_finite).ok_or_else(|| no(422, "\"payload\" isn't valid JSON"))?,
        };
        if is_pattern(&channel) {
            return Err(no(422, format!("\"{}\" stands for many channels: write the name of one", mask::cut(&channel, 100))));
        }
        if let (_, Some(e)) = hub.send(&channel, payload) {
            return Err(no(500, e));
        }
        ok([("ok", Json::Bool(true)), ("registered", Json::Bool(hub.is_registered(&channel)))])
    }

    pub(super) fn schedules(&self) -> Answer {
        let runs = self.runs.as_ref().ok_or_else(unknown)?;
        // (a run of this server is noted as ended before it can run again here: until then it shows as running)
        let (busy, tasks, known) = (runs.busy(), runs.schedule.tasks(), runs.store.runs());
        let keys = crate::dev::activity::task_keys(tasks.iter().map(|t| t.name.as_str()));
        let list = tasks.iter().zip(&keys).enumerate().map(|(i, (t, key))| {
            let run = known.get(key).cloned().unwrap_or_default();
            let last = run.last.map_or(Json::Null, |r| Json::from_pairs([
                ("startedAt", Json::Int(r.started_at())), ("status", Json::from(r.status.as_str())), ("durationMs", r.duration_ms.map_or(Json::Null, |n| Json::Float(hundredths(n)))), ("error", text(r.error.as_deref())),
            ]));
            Json::from_pairs([
                ("id", Json::from(format!("{i}:{}", t.name))),
                ("name", Json::from(t.name.as_str())),
                ("description", Json::Null),
                ("expression", Json::from(t.expression.raw.as_str())),
                ("timezone", Json::from("UTC")),
                ("problem", text(t.expression.problem.as_deref())),
                ("nextRun", t.expression.next_run(now_unix()).map_or(Json::Null, |n| Json::Int(n as i64))),
                ("running", if crate::dev::lock::THERE { Json::Bool(run.running || busy.contains(key)) } else { Json::Null }),
                ("lastRun", last),
            ])
        });
        ok([("scope", scope(true)), ("tasks", Json::Array(list.collect()))])
    }

    pub(super) fn run_task(&self, body: &Fields) -> Answer {
        let runs = self.runs.as_ref().ok_or_else(unknown)?;
        let id = body.id("id")?.ok_or_else(|| no(400, "An id is required"))?;
        answer(runs.run(&id).ok_or_else(|| no(404, "No task has this id"))?)
    }

    pub(super) fn mails(&self) -> Answer {
        let list = self.activity.mails().into_iter().map(|(id, m)| {
            let mut out = Json::from_pairs([("id", Json::from(id))]);
            for k in ["sentAt", "to", "recipients", "subject", "transport", "status", "error"] {
                out.insert(k, m.get(k).cloned().unwrap_or(Json::Null));
            }
            out
        });
        ok([("scope", scope(true)), ("messages", Json::Array(list.collect()))])
    }

    pub(super) fn mail(&self, req: &Request) -> Answer {
        let id = req.query_param("id").map(str::trim).filter(|i| !i.is_empty()).ok_or_else(|| no(400, "An id is required"))?;
        // (compared with those there are, and never a file's name)
        let (id, mail) = self.activity.mails().into_iter().find(|m| m.0 == id).ok_or_else(|| no(404, "This mail is no longer kept"))?;
        let mut out = Json::from_pairs([("id", Json::from(id))]);
        for (k, v) in mail.as_object().unwrap_or_default() {
            out.insert(k.as_str(), v.clone());
        }
        answer(out)
    }

    pub(super) fn clear_mails(&self) -> Answer {
        self.activity.clear_mails();
        ok([("ok", Json::Bool(true))])
    }

    /// Lets Studio list these tasks and run them. (An app of `lynrs` has this.) In a program written by hand a task that is
    /// run from Studio runs in the server's own process.
    pub fn use_schedule(&mut self, tasks: &crate::schedule::Scheduler) {
        self.runs = Some(taskruns::TaskRuns::new(tasks.clone(), self.activity.clone(), None));
    }

    /// Keeps the last mails and the last run of each task of this process for Studio, in the project's cache folder, as long
    /// as Studio is in use here. (An app of `lynrs` does this by itself, in development.) Not in production.
    pub fn keep_activity(&self) {
        if !self.production {
            self.activity.renew();
            self.activity.prune_mails();
            crate::dev::activity::keep_in(Some(self.activity.clone()));
        }
    }
}

/// Whether every number of it can be sent on.
fn is_finite(j: &Json) -> bool {
    match j {
        Json::Float(n) => n.is_finite(),
        Json::Array(all) => all.iter().all(is_finite),
        Json::Object(all) => all.iter().all(|(_, v)| is_finite(v)),
        _ => true,
    }
}
