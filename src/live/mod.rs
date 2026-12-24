//! Realtime `live()` Subscriptions, EventBus, and BroadcastHub.
//!
//! Security hardening (H-19):
//! - Deny-by-default channels: every channel requires a matching registered `channel(pattern, guard)` returning `true`.
//! - Request with no `channels` query param gets HTTP 400 (never broadcasts everything!).
//! - Maximum 32 channels per request (`MAX_LIVE_CHANNELS = 32`).
//! - Guards re-evaluated on every poll / SSE stream request.
//! - ETag `304 Not Modified`, native SSE (`?stream=1`), DB `watch(table)` auto-invalidation,
//!   and scale-out Redis RESP2 & Mercure (`OutboundClient`) publish transports.

use std::collections::BTreeMap;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, RwLock};

use crate::cache::{RedisClient, RedisReply};
use crate::crypto::sha256_hex;
use crate::db::Connection;
use crate::http::outbound::{OutboundClient, OutboundRequest};
use crate::http::request::Request;
use crate::http::response::Response;
use crate::http::security::percent_encode_segment;
use crate::json::Json;
use crate::sync::Held;

pub const MAX_LIVE_CHANNELS: usize = 32;
const MAX_HISTORY: usize = 512;

pub type ChannelGuard = Arc<dyn Fn(&Request, &str) -> bool + Send + Sync>;

#[derive(Debug, Clone)]
pub struct LiveEvent {
    pub seq: u64,
    pub channel: String,
    pub payload: Json,
}

#[derive(Clone)]
pub enum LiveTransport {
    Local,
    Redis(RedisClient),
    Mercure {
        hub_url: String,
        jwt: String,
        outbound: OutboundClient,
    },
}

struct LiveInner {
    /// Where the events are, when other processes of the app have them too. (Those of Redis are in Redis.)
    db: Option<Connection>,
    /// The number of the newest event
    last: u64,
    /// Nobody knows any more what happened up to this number: before this process began, or longer ago than `events` goes back
    before: u64,
    events: Vec<LiveEvent>,
    channel_guards: Vec<(String, ChannelGuard)>, // (pattern, guard)
    watched_tables: BTreeMap<String, String>,    // table -> channel
    transport: LiveTransport,
}

#[derive(Clone)]
pub struct LiveHub {
    inner: Arc<RwLock<LiveInner>>,
    /// How many events went to the database
    stored: Arc<AtomicU64>,
    /// Until when no page asks for the newest number: whoever has it didn't answer
    silent_until: Arc<AtomicU64>,
}

impl Default for LiveHub {
    fn default() -> Self {
        Self::new()
    }
}

impl LiveHub {
    pub fn new() -> Self {
        let now = clock();
        Self {
            inner: Arc::new(RwLock::new(LiveInner {
                db: None,
                last: now,
                before: now,
                events: Vec::new(),
                channel_guards: Vec::new(),
                watched_tables: BTreeMap::new(),
                transport: LiveTransport::Local,
            })),
            stored: Arc::default(),
            silent_until: Arc::default(),
        }
    }

    /// Keeps the events in the app's database, so that every process with this database tells of them: several servers, the
    /// queue's worker, services. An event that is published in a transaction counts when that is committed.
    pub fn use_database(&self, db: &Connection) -> Result<(), String> {
        db.prepare("live events", |db| db.exec("CREATE TABLE IF NOT EXISTS _lyn_live (id INTEGER PRIMARY KEY AUTOINCREMENT, channel TEXT NOT NULL, payload TEXT NOT NULL)"))?;
        self.inner.write().held().db = Some(db.clone());
        Ok(())
    }

    /// Whether there is a rule for any channel.
    pub fn has_channels(&self) -> bool {
        !self.inner.read().held().channel_guards.is_empty()
    }

    /// Whether other processes get the events too.
    pub fn is_shared(&self) -> bool {
        let g = self.inner.read().held();
        g.db.is_some() || matches!(g.transport, LiveTransport::Redis(_))
    }

    /// Keeps the events in Redis, for all servers of the app that use it. Each is also sent to the Redis channel
    /// `lyn:live:<channel>`, for other programs to listen to.
    pub fn use_redis(&self, client: RedisClient) {
        self.inner.write().held().transport = LiveTransport::Redis(client);
    }

    pub fn use_mercure(&self, hub_url: impl Into<String>, jwt: impl Into<String>, outbound: OutboundClient) {
        self.inner.write().held().transport = LiveTransport::Mercure {
            hub_url: hub_url.into(),
            jwt: jwt.into(),
            outbound,
        };
    }

    /// Registers a channel pattern (`"orders"`, `"orders.*"`, `"jobs.*"`) with an authorization guard (H-19).
    pub fn channel(
        &self,
        pattern: impl Into<String>,
        guard: impl Fn(&Request, &str) -> bool + Send + Sync + 'static,
    ) {
        self.inner
            .write()
            .held()
            .channel_guards
            .push((pattern.into(), Arc::new(guard)));
    }

    /// Tells the channel of each write that changed a row of `table`, through this connection or a clone: once it is committed.
    pub fn watch(&self, db: &Connection, table: impl Into<String>, channel: impl Into<String>) {
        let tbl = table.into();
        let ch = channel.into();
        self.inner.write().held().watched_tables.insert(tbl.clone(), ch.clone());
        let hub = self.clone();
        db.add_write_hook(Arc::new(move |mutated| {
            if mutated.eq_ignore_ascii_case(&tbl) {
                let mut payload = Json::object();
                payload.insert("table", Json::from(mutated));
                payload.insert("event", Json::from("changed"));
                let (told, ch) = (hub.clone(), ch.clone());
                hub.for_good(move || {
                    told.publish(&ch, payload);
                });
            }
        }));
    }

    /// Does something at once, or, when this thread has a transaction open in the database that has the events, after that: the
    /// write was in another database, and stays also when that transaction is rolled back.
    fn for_good(&self, f: impl FnOnce() + Send + 'static) {
        let db = {
            let g = self.inner.read().held();
            g.db.clone().filter(|_| !matches!(g.transport, LiveTransport::Redis(_)))
        };
        match db {
            Some(db) => db.when_free(f),
            None => f(),
        }
    }

    /// Says that something happened on a channel: the number of the event, or 0 if it could not be noted.
    pub fn publish(&self, channel: &str, payload: Json) -> u64 {
        let (seq, problem) = self.send(channel, payload);
        if let Some(e) = problem {
            eprintln!("[lyn] nobody hears of the live event on '{}': {}", channel, crate::dev::mask::message(&e));
        }
        seq
    }

    /// The same, and what went wrong.
    pub(crate) fn send(&self, channel: &str, payload: Json) -> (u64, Option<String>) {
        let (db, transport) = {
            let g = self.inner.read().held();
            (g.db.clone(), g.transport.clone())
        };
        let noted = match (&transport, &db) {
            (LiveTransport::Redis(client), _) => to_redis(client, channel, &payload),
            (_, Some(db)) => to_database(db, channel, &payload, self.stored.fetch_add(1, Ordering::Relaxed) % 64 == 0),
            _ => {
                let mut g = self.inner.write().held();
                let seq = clock().max(g.last + 1);
                g.last = seq;
                if g.events.len() >= MAX_HISTORY {
                    g.before = g.events.remove(0).seq;
                }
                g.events.push(LiveEvent { seq, channel: channel.to_string(), payload: payload.clone() });
                Ok(seq)
            }
        };
        let (seq, mut problem) = match noted {
            Ok(n) => (n, None),
            Err(e) => (0, Some(e)),
        };

        match transport {
            LiveTransport::Local | LiveTransport::Redis(_) => {}
            LiveTransport::Mercure {
                hub_url,
                jwt,
                outbound,
            } => {
                let body = format!(
                    "topic={}&data={}",
                    percent_encode_segment(channel),
                    percent_encode_segment(&payload.to_json_string())
                );
                let req = OutboundRequest::new("POST", hub_url)
                    .header("Authorization", format!("Bearer {}", jwt))
                    .header("Content-Type", "application/x-www-form-urlencoded")
                    .body(body.into_bytes());
                let refused = match outbound.send(&req) {
                    Ok(res) if (200..300).contains(&res.status) => None,
                    Ok(res) => Some(format!("the Mercure hub answered with the status {}", res.status)),
                    Err(e) => Some(format!("the Mercure hub: {}", e)),
                };
                problem = problem.or(refused);
            }
        }
        (seq, problem)
    }

    /// What Studio shows of it: the newest events, and the channels.
    pub(crate) fn listing(&self) -> Listing {
        let (db, transport, mut channels) = {
            let g = self.inner.read().held();
            let names: Vec<String> = g.channel_guards.iter().map(|c| c.0.clone()).collect();
            (g.db.clone(), g.transport.clone(), names)
        };
        let (transport, shared, found) = match (&transport, &db) {
            (LiveTransport::Redis(c), _) => ("redis", true, newest_in_redis(c)),
            (LiveTransport::Mercure { .. }, Some(db)) => ("mercure", true, newest_in_database(db)),
            (_, Some(db)) => ("database", true, newest_in_database(db)),
            (t, None) => {
                let g = self.inner.read().held();
                let events = g.events.iter().rev().take(EVENTS_SHOWN).map(|e| (e.seq as i64, e.channel.clone(), e.payload.to_json_string())).collect();
                (if matches!(t, LiveTransport::Local) { "memory" } else { "mercure" }, false, Ok((events, g.events.iter().rev().map(|e| e.channel.clone()).collect())))
            }
        };
        let (events, error) = match found {
            Ok((events, more)) => {
                channels.extend(more);
                (Some(events), None)
            }
            Err(e) => (None, Some(e)),
        };
        let mut seen = std::collections::BTreeSet::new();
        channels.retain(|c| seen.insert(c.clone()));
        channels.truncate(CHANNELS_SHOWN);
        Listing { transport, shared, error, channels, events }
    }

    /// Whether a rule says who may follow this channel.
    pub(crate) fn is_registered(&self, channel: &str) -> bool {
        self.inner.read().held().channel_guards.iter().any(|(pat, _)| pattern_matches(pat, channel))
    }

    /// The number of the newest event: what happens from now on has a higher one. (0 when none is kept.)
    pub(crate) fn newest(&self) -> Result<u64, String> {
        let (db, redis) = {
            let g = self.inner.read().held();
            match (&g.transport, &g.db) {
                (LiveTransport::Redis(c), _) => (None, Some(c.clone())),
                (_, Some(db)) => (Some(db.clone()), None),
                _ => return Ok(g.last),
            }
        };
        match (redis, db) {
            (Some(c), _) => newest_number_in_redis(&c),
            (_, db) => db.map_or(Ok(0), |db| newest_number_in_database(&db)),
        }
    }

    /// The number that a page which is made now starts with. It is 0 when nobody can say one: the page gets every event that is
    /// kept then, and loads its values once more. A Redis that doesn't answer isn't asked again by the next pages at once, which
    /// would all wait for it.
    pub(crate) fn newest_for_page(&self) -> u64 {
        const QUIET: u64 = 5_000;
        if clock() < self.silent_until.load(Ordering::Relaxed) {
            return 0;
        }
        self.newest().unwrap_or_else(|e| {
            self.silent_until.store(clock() + QUIET, Ordering::Relaxed);
            eprintln!("[lyn] pages with live values ask for all events, as the number of the newest isn't known: {}", crate::dev::mask::message(&e));
            0
        })
    }

    /// What happened after `cursor`.
    fn after(&self, cursor: u64) -> Result<News, String> {
        let (db, redis) = {
            let g = self.inner.read().held();
            let redis = if let LiveTransport::Redis(c) = &g.transport { Some(c.clone()) } else { None };
            if g.db.is_none() && redis.is_none() {
                return Ok(News { newest: g.last, unknown: (cursor < g.before).then_some(g.before), events: g.events.iter().filter(|e| e.seq > cursor).cloned().collect() });
            }
            (g.db.clone(), redis)
        };
        let news = |newest: u64, events: Vec<LiveEvent>| News {
            newest: events.last().map_or(newest, |e| e.seq.max(newest)),
            // (as many as are kept: there may have been more)
            unknown: events.first().filter(|_| events.len() >= MAX_HISTORY).map(|e| e.seq - 1),
            events,
        };
        let since = i64::try_from(cursor).unwrap_or(i64::MAX);
        // (the newest first: an event that comes in between is then in the list, and not passed over)
        if let Some(c) = redis {
            let newest = newest_number_in_redis(&c)?;
            let RedisReply::List(list) = c.call(&["ZRANGEBYSCORE", REDIS_EVENTS, &format!("({}", since), "+inf"])? else {
                return Err("Redis: ZRANGEBYSCORE didn't answer with a list".into());
            };
            return Ok(news(newest, list.iter().filter_map(|e| if let RedisReply::Text(t) = e { event(t) } else { None }).collect()));
        }
        let Some(db) = db else { return Err("there is nowhere to look".into()) };
        let newest = newest_number_in_database(&db)?;
        let events = db
            .query("SELECT id, channel, payload FROM _lyn_live WHERE id > ? ORDER BY id", &[since.into()])?
            .iter()
            .map(|r| {
                let text = |k: &str| r.get(k).and_then(|v| v.as_str()).unwrap_or("");
                LiveEvent { seq: r.get("id").and_then(|v| v.as_i64()).unwrap_or(0) as u64, channel: text("channel").into(), payload: Json::parse(text("payload")).unwrap_or(Json::Null) }
            })
            .collect();
        Ok(news(newest, events))
    }

    /// Evaluates channel authorization (deny-by-default — H-19).
    pub fn authorize(&self, req: &Request, channel: &str) -> bool {
        let guards = self.inner.read().held().channel_guards.clone();
        for (pat, guard) in guards {
            if pattern_matches(&pat, channel) {
                return guard(req, channel);
            }
        }
        false // H-19: Deny by default!
    }

    pub fn stats_json(&self) -> Json {
        let all = self.after(0).unwrap_or_default();
        let g = self.inner.read().held();
        let mut obj = Json::object();
        obj.insert("cursor", Json::Int(all.newest as i64));
        obj.insert("bufferedEvents", Json::Int(all.events.len() as i64));
        obj.insert("channels", Json::Int(g.channel_guards.len() as i64));
        obj.insert("watchedTables", Json::Int(g.watched_tables.len() as i64));
        obj
    }

    /// Handles `GET /_lyn/live?channels=a,b&cursor=0[&stream=1]` (H-19).
    pub fn handle_http(&self, req: &Request) -> Response {
        let channels_raw = req.query_param("channels").unwrap_or("").trim();
        let requested: Vec<&str> = channels_raw
            .split(',')
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .collect();

        // H-19: Missing channels list -> 400 Bad Request
        if requested.is_empty() {
            return Response::json_raw(400, r#"{"error":"Missing required 'channels' query parameter"}"#);
        }
        if requested.len() > MAX_LIVE_CHANNELS {
            return Response::json_raw(400, r#"{"error":"Too many channels requested (max 32)"}"#);
        }

        // H-19: Authorize EVERY requested channel on EVERY poll/stream
        for ch in &requested {
            if !self.authorize(req, ch) {
                return Response::json_raw(403, r#"{"error":"Forbidden live channel"}"#);
            }
        }

        // (`since` is what the browser's runtime calls it)
        let is_stream = req.query_param("stream").map(|v| v == "1" || v == "true").unwrap_or(false);
        let asked: u64 = req
            .query_param("cursor")
            .or_else(|| req.query_param("since"))
            .and_then(|s| s.parse().ok())
            .unwrap_or(0);
        // (an EventSource comes back with the address that it had, and says here what it got last)
        let had = req.header("last-event-id").filter(|_| is_stream).and_then(|s| s.trim().parse().ok()).unwrap_or(0);
        let cursor = asked.max(had);

        let News { newest: latest_cursor, unknown, events: mut matching } = self.after(cursor).unwrap_or_else(|e| {
            // (the browser asks again from where it was)
            eprintln!("[lyn] live events can't be read: {}", crate::dev::mask::message(&e));
            News { newest: cursor, ..Default::default() }
        });
        matching.retain(|e| requested.iter().any(|ch| *ch == e.channel));
        // Something may have happened that nobody can tell any more. A page that was open then hears once that each of its
        // channels has news. (`null` gives no value a new one: the browser calls the function of the channel again)
        if let Some(seq) = unknown.filter(|_| cursor > 0) {
            matching.splice(0..0, requested.iter().map(|c| LiveEvent { seq, channel: c.to_string(), payload: Json::Null }));
        }

        let mut ev_arr = Vec::with_capacity(matching.len());
        for e in &matching {
            let mut m = Json::object();
            m.insert("seq", Json::Int(e.seq as i64));
            m.insert("channel", Json::from(e.channel.as_str()));
            m.insert("payload", e.payload.clone());
            ev_arr.push(m);
        }
        let mut body = Json::object();
        body.insert("cursor", Json::Int(latest_cursor as i64));
        body.insert("events", Json::Array(ev_arr));

        if is_stream {
            let sse = format!(
                "id: {}\nevent: lyn\ndata: {}\n\n",
                latest_cursor,
                body.to_json_string()
            );
            let mut res = Response::bytes(200, "text/event-stream; charset=utf-8", sse.into_bytes());
            let _ = res.set_header("Cache-Control", "no-cache");
            return res;
        }

        let etag_src = format!("{}:{}", requested.join(","), latest_cursor);
        let etag = format!("\"{}\"", &sha256_hex(etag_src.as_bytes())[..16]);
        if matching.is_empty() && req.header("if-none-match") == Some(etag.as_str()) {
            let mut r = Response::new(304, Vec::new());
            let _ = r.set_header("ETag", &etag);
            return r;
        }

        let mut res = Response::json(200, &body);
        let _ = res.set_header("ETag", &etag);
        let _ = res.set_header("Cache-Control", "no-store");
        res
    }
}

/// What happened after a number that somebody asks with.
#[derive(Default)]
struct News {
    newest: u64,
    /// Up to this number there may have been events that aren't kept any more
    unknown: Option<u64>,
    events: Vec<LiveEvent>,
}

/// The clock's milliseconds. No event gets a number below them, so the numbers never start over: not with a new process, nor
/// when a database or Redis lost what it had. An open page asks for what came after the last number that it saw.
fn clock() -> u64 {
    std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).map_or(0, |d| d.as_millis() as u64)
}

/// Whether a name stands for many channels.
pub(crate) fn is_pattern(name: &str) -> bool {
    name.ends_with('*')
}

const EVENTS_SHOWN: usize = 50;
const CHANNELS_SHOWN: usize = 200;

/// The number, channel and payload (as JSON) of each event, newest first.
type Kept = Vec<(i64, String, String)>;

pub(crate) struct Listing {
    pub transport: &'static str,
    pub shared: bool,
    pub error: Option<String>,
    pub channels: Vec<String>,
    pub events: Option<Kept>,
}

fn newest_number_in_database(db: &Connection) -> Result<u64, String> {
    Ok(db.scalar_int("SELECT MAX(id) FROM _lyn_live", &[])? as u64)
}

fn newest_number_in_redis(c: &RedisClient) -> Result<u64, String> {
    Ok(c.get(REDIS_SEQ)?.and_then(|n| n.parse().ok()).unwrap_or(0))
}

/// The newest events, and the channels of all that are kept.
fn newest_in_database(db: &Connection) -> Result<(Kept, Vec<String>), String> {
    // (reading makes no table)
    if db.query("SELECT 1 FROM sqlite_master WHERE type = 'table' AND name = '_lyn_live'", &[])?.is_empty() {
        return Ok((Vec::new(), Vec::new()));
    }
    let text = |r: &crate::db::Row, k: &str| r.get(k).and_then(|v| v.as_str()).unwrap_or("").to_string();
    // (a character is a byte or more, so that is enough to see whether it is too long to show)
    let events = db.query("SELECT id, channel, substr(payload, 1, 8193) AS payload FROM _lyn_live ORDER BY id DESC LIMIT ?", &[(EVENTS_SHOWN as i64).into()])?;
    let channels = db.query("SELECT channel FROM (SELECT id, channel FROM _lyn_live ORDER BY id DESC LIMIT 1000) GROUP BY channel ORDER BY MAX(id) DESC", &[])?;
    Ok((
        events.iter().map(|r| (r.get("id").and_then(|v| v.as_i64()).unwrap_or(0), text(r, "channel"), text(r, "payload"))).collect(),
        channels.iter().map(|r| text(r, "channel")).collect(),
    ))
}

fn newest_in_redis(c: &RedisClient) -> Result<(Kept, Vec<String>), String> {
    let RedisReply::List(all) = c.call(&["ZREVRANGE", REDIS_EVENTS, "0", &(MAX_HISTORY - 1).to_string()])? else {
        return Err("Redis: ZREVRANGE didn't answer with a list".into());
    };
    let (mut events, mut channels) = (Vec::new(), Vec::new());
    for e in all.iter().filter_map(|e| if let RedisReply::Text(t) = e { event(t).map(|e| (e, t)) } else { None }) {
        let (event, text) = e;
        if events.len() < EVENTS_SHOWN {
            // (its own text: in the channel's name the quotes of this would be escaped)
            let payload = text.split_once(",\"payload\":").and_then(|(_, p)| p.trim_end().strip_suffix('}')).map_or_else(|| event.payload.to_json_string(), str::to_string);
            events.push((event.seq as i64, event.channel.clone(), payload));
        }
        channels.push(event.channel);
    }
    Ok((events, channels))
}

const REDIS_SEQ: &str = "lyn:live:seq";
const REDIS_EVENTS: &str = "lyn:live:events";

/// Numbers the event and puts it where the others are, in one step: nobody sees a number whose event isn't there yet.
const REDIS_PUBLISH: &str = "local n = redis.call('INCR', KEYS[1]) \
if n < tonumber(ARGV[4]) then \
n = tonumber(ARGV[4]) \
redis.call('SET', KEYS[1], string.format('%.0f', n)) \
end \
local id = string.format('%.0f', n) \
local e = '{\"seq\":' .. id .. ',' .. string.sub(ARGV[1], 2) \
redis.call('ZADD', KEYS[2], id, e) \
redis.call('ZREMRANGEBYRANK', KEYS[2], 0, -(tonumber(ARGV[2]) + 1)) \
redis.call('PUBLISH', ARGV[3], e) \
return n";

fn to_redis(client: &RedisClient, channel: &str, payload: &Json) -> Result<u64, String> {
    let mut e = Json::object();
    e.insert("channel", Json::from(channel));
    e.insert("payload", payload.clone());
    let to = format!("lyn:live:{}", channel);
    match client.call(&["EVAL", REDIS_PUBLISH, "2", REDIS_SEQ, REDIS_EVENTS, &e.to_json_string(), &MAX_HISTORY.to_string(), &to, &clock().to_string()])? {
        RedisReply::Int(n) => Ok(n as u64),
        _ => Err("Redis: EVAL didn't answer with a number".into()),
    }
}

/// `tidy`: now and then the old ones go.
fn to_database(db: &Connection, channel: &str, payload: &Json, tidy: bool) -> Result<u64, String> {
    // (`sqlite_sequence` has the highest number that there ever was, also of a row that is gone)
    let id = db.query(
        "INSERT INTO _lyn_live (id, channel, payload) VALUES (MAX(?, 1 + COALESCE((SELECT seq FROM sqlite_sequence WHERE name = '_lyn_live'), 0)), ?, ?) RETURNING id",
        &[(clock() as i64).into(), channel.into(), payload.to_json_string().into()],
    )?;
    if tidy {
        // (the event is there, whatever becomes of the old ones)
        if let Err(e) = db.execute("DELETE FROM _lyn_live WHERE id <= (SELECT id FROM _lyn_live ORDER BY id DESC LIMIT 1 OFFSET ?)", &[(MAX_HISTORY as i64).into()]) {
            eprintln!("[lyn] the old live events stay: {}", crate::dev::mask::message(&e));
        }
    }
    Ok(id.first().and_then(|r| r.get("id")).and_then(|v| v.as_i64()).unwrap_or(0) as u64)
}

/// An event as it is in Redis.
fn event(text: &str) -> Option<LiveEvent> {
    let j = Json::parse(text).ok()?;
    Some(LiveEvent { seq: j.get("seq")?.as_i64()? as u64, channel: j.get("channel")?.as_str()?.into(), payload: j.get("payload")?.clone() })
}

/// In-process typed EventBus (pub/sub listeners).
pub type EventListener = Arc<dyn Fn(&str, &Json) + Send + Sync>;

#[derive(Clone, Default)]
pub struct EventBus {
    listeners: Arc<RwLock<BTreeMap<String, Vec<EventListener>>>>,
}

impl EventBus {
    pub fn new() -> Self {
        Self::default()
    }

    pub fn on(&self, event: impl Into<String>, listener: impl Fn(&str, &Json) + Send + Sync + 'static) {
        self.listeners
            .write()
            .held()
            .entry(event.into())
            .or_default()
            .push(Arc::new(listener));
    }

    pub fn emit(&self, event: &str, payload: &Json) {
        let list = {
            let g = self.listeners.read().held();
            let mut all = g.get(event).cloned().unwrap_or_default();
            if let Some(wild) = g.get("*") {
                all.extend(wild.iter().cloned());
            }
            all
        };
        for l in list {
            l(event, payload);
        }
    }
}

fn pattern_matches(pattern: &str, channel: &str) -> bool {
    if pattern == "*" || pattern == channel {
        return true;
    }
    if let Some(prefix) = pattern.strip_suffix('*') {
        return channel.starts_with(prefix);
    }
    false
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Redis is asked for the newest events, and what is in it is somebody else's too.
    #[test]
    fn what_redis_has() {
        use crate::cache::redis::stand_in::{server, text};
        use std::sync::Mutex;
        let kept: Arc<Mutex<Vec<String>>> = Arc::default();
        let all = kept.clone();
        let address = server(move |args| {
            let mut all = all.lock().unwrap();
            match args[..] {
                ["EVAL", REDIS_PUBLISH, "2", REDIS_SEQ, REDIS_EVENTS, e, "512", to, now] => {
                    assert!(to.starts_with("lyn:live:") && clock().abs_diff(now.parse().unwrap()) < 60_000);
                    let n = all.len() + 1;
                    all.push(format!("{{\"seq\":{},{}", n, &e[1..]));
                    format!(":{n}\r\n")
                }
                ["ZREVRANGE", REDIS_EVENTS, "0", "511"] => format!("*{}\r\n{}", all.len(), all.iter().rev().map(|e| text(e)).collect::<String>()),
                _ => format!("-ERR unknown command '{}'\r\n", args[0]),
            }
        });
        let h = LiveHub::new();
        h.channel("room:*", |_, _| true);
        h.use_redis(RedisClient::new(address));
        let odd = r#"x","payload":[1],"y":"é🫖"#; // (a name that looks like the text around it)
        let payload = Json::parse(r#"{"b":1.0,"a":[null,"</script>"]}"#).unwrap();
        assert_eq!((h.send(odd, payload.clone()), h.send("room:1", Json::Null)), ((1, None), (2, None)));
        kept.lock().unwrap().extend(["not an event".to_string(), "{\"seq\":\"x\"}".into(), "[]".into()]);
        let l = h.listing();
        assert_eq!((l.transport, l.shared, l.error.as_deref()), ("redis", true, None));
        assert_eq!(l.events.unwrap(), [(2, "room:1".into(), "null".into()), (1, odd.into(), payload.to_json_string())]);
        assert_eq!(l.channels, ["room:*", "room:1", odd]);
        // More than are shown: the newest fifty, and the channels of all
        kept.lock().unwrap().clear();
        for i in 0..60 {
            h.publish(&format!("c{i}"), Json::Int(i));
        }
        let l = h.listing();
        let events = l.events.unwrap();
        assert_eq!((events.len(), &events[0], events[49].0, l.channels.len()), (50, &(60, "c59".into(), "59".into()), 11, 61));

        // One that answers something else, that refuses, and that is gone: no event is made up
        for (answer, says) in [(":1\r\n", "didn't answer with a list"), ("-NOAUTH Authentication required.\r\n", "NOAUTH")] {
            h.use_redis(RedisClient::new(server(move |_| answer.into())));
            let l = h.listing();
            assert!(l.events.is_none() && l.error.as_ref().is_some_and(|e| e.contains(says)), "{:?}", l.error);
            assert_eq!(l.channels, ["room:*"]);
        }
        let (n, why) = h.send("room:1", Json::Null);
        assert!(n == 0 && why.unwrap().contains("NOAUTH"));
        assert_eq!(h.publish("room:1", Json::Null), 0, "whoever publishes goes on");
        h.use_redis(RedisClient::new("127.0.0.1:1"));
        assert!(h.listing().error.is_some() && h.send("room:1", Json::Null).1.is_some());
    }

    /// A page is made also when Redis is down, and the next ones don't wait for it either.
    #[test]
    fn a_page_without_a_number() {
        // (in memory there always is one)
        let memory = LiveHub::new();
        let one = memory.publish("orders", Json::Null);
        assert!(one > 0 && memory.newest_for_page() == one);
        use crate::cache::redis::stand_in::{server, text};
        let asked = Arc::new(AtomicU64::new(0));
        let (n, says) = (asked.clone(), Arc::new(RwLock::new("-LOADING it isn't ready\r\n".to_string())));
        let answer = says.clone();
        let address = server(move |_| {
            n.fetch_add(1, Ordering::SeqCst);
            answer.read().unwrap().clone()
        });
        let h = LiveHub::new();
        h.use_redis(RedisClient::new(address));
        assert_eq!([h.newest_for_page(), h.newest_for_page(), h.clone().newest_for_page()], [0, 0, 0]);
        assert_eq!(asked.load(Ordering::SeqCst), 1);
        *says.write().unwrap() = text("1790000000123");
        assert_eq!(h.newest_for_page(), 0, "not yet");
        h.silent_until.store(clock() - 1, Ordering::Relaxed);
        assert_eq!([h.newest_for_page(), h.newest_for_page()], [1790000000123; 2]);
        assert_eq!(asked.load(Ordering::SeqCst), 3);
    }

    /// Old events that can't be removed are no reason to say that nobody hears of the new one.
    #[cfg(feature = "sqlite")]
    #[test]
    fn old_events_that_stay() {
        let (h, db) = (LiveHub::new(), Connection::open_memory().unwrap());
        h.use_database(&db).unwrap();
        db.exec("CREATE TRIGGER stuck BEFORE DELETE ON _lyn_live BEGIN SELECT RAISE(ABORT, 'the disk is full'); END").unwrap();
        let numbers: Vec<_> = (0..700).map(|_| h.send("orders", Json::Null)).collect();
        assert!(numbers.iter().all(|(n, problem)| *n > 0 && problem.is_none()) && numbers.windows(2).all(|w| w[0].0 < w[1].0));
        assert_eq!(db.scalar_int("SELECT COUNT(*) FROM _lyn_live", &[]), Ok(700));
        db.exec("DROP TRIGGER stuck").unwrap();
        (0..64).for_each(|_| assert!(h.send("orders", Json::Null).1.is_none()));
        assert!(db.scalar_int("SELECT COUNT(*) FROM _lyn_live", &[]).unwrap() <= MAX_HISTORY as i64 + 64);
    }

    /// Two processes with one database, as their hubs: a page hears of what happens in either.
    #[cfg(feature = "sqlite")]
    #[test]
    fn events_in_the_database_reach_every_process() {
        let db = Connection::open_memory().unwrap();
        let (a, b) = (LiveHub::new(), LiveHub::new());
        for h in [&a, &b] {
            h.use_database(&db).unwrap();
            h.channel("orders", |_, _| true);
        }
        let ask = |h: &LiveHub, since: u64| {
            let r = h.handle_http(&Request::new("GET", format!("/_lyn/live?channels=orders&since={since}").as_str()));
            let j = Json::parse(&r.body_string()).unwrap();
            let said: Vec<i64> = j["events"].as_array().unwrap().iter().map(|e| e["payload"].as_i64().unwrap()).collect();
            (j["cursor"].as_i64().unwrap() as u64, said)
        };
        let first = a.publish("orders", Json::Int(1));
        b.publish("orders", Json::Int(2));
        let third = a.publish("other", Json::Int(3));
        assert_eq!((ask(&a, 0), ask(&b, first)), ((third, vec![1, 2]), (third, vec![2])));
        assert_eq!(ask(&b, third), (third, vec![]));
        // What is rolled back never happened
        let _ = db.transaction(true, |_| -> Result<(), String> {
            a.publish("orders", Json::Int(4));
            Err("no".into())
        });
        assert_eq!(ask(&b, third), (third, vec![]));
        // A watched table, through either
        a.watch(&db, "things", "orders");
        db.exec("CREATE TABLE things (id INTEGER PRIMARY KEY)").unwrap();
        db.execute("INSERT INTO things DEFAULT VALUES", &[]).unwrap();
        let raw = b.handle_http(&Request::new("GET", format!("/_lyn/live?channels=orders&since={third}").as_str())).body_string();
        assert!(raw.contains("things"), "{raw}");
        // Old events go, the numbers go on
        let numbers: Vec<u64> = (0..700).map(|n| if n % 3 == 0 { &a } else { &b }.publish("orders", Json::Int(n))).collect();
        assert!(third < numbers[0] && numbers.windows(2).all(|n| n[0] < n[1]));
        let kept = db.scalar_int("SELECT COUNT(*) FROM _lyn_live", &[]).unwrap();
        assert!((512..=640).contains(&kept), "{kept}");
        assert_eq!(ask(&b, numbers[698]), (numbers[699], vec![699]));
    }

    #[test]
    fn live_hub_is_deny_by_default_and_supports_etag_and_sse() {
        let hub = LiveHub::new();
        hub.channel("orders.*", |req, _| req.user_id.is_some());

        // Missing channels -> 400 (H-19)
        let req_empty = Request::new("GET", "/_lyn/live");
        assert_eq!(hub.handle_http(&req_empty).status, 400);

        // Unauthorized / unknown channel -> 403 (H-19)
        let req_guest = Request::new("GET", "/_lyn/live?channels=orders.1");
        assert_eq!(hub.handle_http(&req_guest).status, 403);
        let req_unknown = Request::new("GET", "/_lyn/live?channels=secret");
        assert_eq!(hub.handle_http(&req_unknown).status, 403);

        // Authorized user receives published event & ETag 304 on repeat poll
        hub.publish("orders.1", Json::from("updated"));
        let mut req_auth = Request::new("GET", "/_lyn/live?channels=orders.1&cursor=0");
        req_auth.user_id = Some("u1".into());
        let res1 = hub.handle_http(&req_auth);
        assert_eq!(res1.status, 200);
        assert!(res1.body_string().contains("updated"));
        let etag = res1.header("ETag").unwrap().to_string();

        let cursor = &Json::parse(&res1.body_string()).unwrap()["cursor"];
        let mut req_304 = Request::new("GET", format!("/_lyn/live?channels=orders.1&cursor={}", cursor.to_json_string()).as_str());
        req_304.user_id = Some("u1".into());
        req_304.set_header("If-None-Match", etag);
        assert_eq!(hub.handle_http(&req_304).status, 304);

        // SSE mode (?stream=1)
        let mut req_sse = Request::new("GET", "/_lyn/live?channels=orders.1&cursor=0&stream=1");
        req_sse.user_id = Some("u1".into());
        let res_sse = hub.handle_http(&req_sse);
        assert_eq!(res_sse.status, 200);
        assert!(res_sse.header("Content-Type").unwrap().contains("text/event-stream"));
        assert!(res_sse.body_string().contains(r#""channel":"orders.1""#), "{}", res_sse.body_string());
        // One that comes back says what it had, and doesn't get that again
        let id = res_sse.body_string().lines().next().unwrap().strip_prefix("id: ").unwrap().to_string();
        for (last, news) in [(id.as_str(), false), ("no number", true), ("1", true)] {
            req_sse.set_header("Last-Event-ID", last);
            assert_eq!(hub.handle_http(&req_sse).body_string().contains(r#""channel":"orders.1""#), news, "{last}");
        }
    }

    #[test]
    fn listeners_of_the_same_process() {
        let (bus, heard) = (EventBus::new(), Arc::new(std::sync::Mutex::new(Vec::new())));
        for name in ["paid", "*", "paid"] {
            let (heard, bus2) = (heard.clone(), bus.clone());
            bus.on(name, move |event, payload| {
                heard.lock().unwrap().push(format!("{name}: {event} {}", payload.to_json_string()));
                if name == "*" && event == "paid" {
                    bus2.on("later", |_, _| ()); // (one that listens may listen and tell too)
                    bus2.emit("sent", &Json::Null);
                }
            });
        }
        bus.emit("paid", &Json::from(7));
        bus.emit("other", &Json::array());
        assert_eq!(*heard.lock().unwrap(), ["paid: paid 7", "paid: paid 7", "*: paid 7", "*: sent null", "*: other []"]);
    }

    #[test]
    fn how_much_is_kept_and_asked_for() {
        let hub = LiveHub::default();
        assert!(!hub.has_channels() && !hub.is_shared());
        hub.channel("*", |_, _| true);
        let numbers: Vec<u64> = (0..600).map(|i| hub.publish("a", Json::Int(i))).collect();
        assert!(numbers.windows(2).all(|n| n[0] < n[1]), "{numbers:?}");
        let [.., before, first, last] = numbers[..] else { panic!() };
        assert_eq!(hub.stats_json().to_json_string(), format!(r#"{{"cursor":{last},"bufferedEvents":512,"channels":1,"watchedTables":0}}"#));
        let ask = |channels: &str| hub.handle_http(&Request::new("GET", format!("/_lyn/live?channels={channels}&since={before}").as_str()));
        assert_eq!(ask("a").body_string(), format!(r#"{{"cursor":{last},"events":[{{"seq":{first},"channel":"a","payload":598}},{{"seq":{last},"channel":"a","payload":599}}]}}"#));
        let names = |n: usize| (0..n).map(|i| format!("c{i}")).collect::<Vec<_>>().join(",");
        assert_eq!((ask(&names(32)).status, ask(&names(33)).status, ask("%20,,%20").status), (200, 400, 400));
        for since in ["-1", "x", "99999999999999999999", "18446744073709551615"] {
            let r = hub.handle_http(&Request::new("GET", format!("/_lyn/live?channels=b&since={since}").as_str()));
            assert_eq!((r.status, r.body_string()), (200, format!(r#"{{"cursor":{last},"events":[]}}"#)), "{since}");
        }
    }

    /// The events go to the Mercure hub, and are kept here as well.
    #[test]
    fn what_a_mercure_hub_gets() {
        use crate::http::outbound::OutboundResponse;
        let got = Arc::new(std::sync::Mutex::new(Vec::new()));
        let seen = got.clone();
        let outbound = OutboundClient::with_mock(move |r| {
            let body = String::from_utf8(r.body.clone()).unwrap();
            let answer = match body.split('&').next() {
                Some("topic=full") => Ok(401),
                Some("topic=gone") => Err("no answer".to_string()),
                _ => Ok(200),
            };
            let key = r.headers.iter().find(|h| h.0 == "Authorization").map_or("", |h| h.1.as_str());
            seen.lock().unwrap().push(format!("{} {} {key} {body}", r.method, r.url));
            answer.map(|status| OutboundResponse { status, headers: Vec::new(), body: Vec::new() })
        });
        let hub = LiveHub::new();
        hub.use_mercure("https://hub.example/.well-known/mercure", "a.b.c", outbound);
        let send = |channel: &str, payload: Json| hub.send(channel, payload).1;
        assert_eq!(send("rooms/1 é&x", Json::from("a+b=c")), None);
        assert_eq!(*got.lock().unwrap(), ["POST https://hub.example/.well-known/mercure Bearer a.b.c topic=rooms%2F1%20%C3%A9%26x&data=%22a%2Bb%3Dc%22"]);
        assert_eq!(send("full", Json::Null).as_deref(), Some("the Mercure hub answered with the status 401"));
        assert_eq!(send("gone", Json::Null).as_deref(), Some("the Mercure hub: no answer"));
        assert!(hub.publish("gone", Json::Null) > 0, "whoever publishes goes on");
        let of = |hub: &LiveHub| {
            let l = hub.listing();
            (l.transport, l.shared, l.events.map(|e| e.len()))
        };
        assert_eq!(of(&hub), ("mercure", false, Some(4)));
        #[cfg(feature = "sqlite")]
        {
            let db = Connection::open_memory().unwrap();
            hub.use_database(&db).unwrap();
            assert_eq!((send("a", Json::Null), of(&hub), hub.is_shared()), (None, ("mercure", true, Some(1)), true));
            db.exec("DROP TABLE _lyn_live").unwrap();
            let (n, why) = hub.send("full", Json::Null);
            assert!(n == 0 && why.is_some_and(|w| w.contains("no such table")), "what went wrong first");
        }
    }

    /// A place for events, as the hub of a process that starts finds it, and how it loses what it has.
    type Place = (&'static str, Box<dyn Fn() -> LiveHub>, Box<dyn Fn()>);

    /// One test at a time has them: a real Redis is there once.
    fn places() -> (std::sync::MutexGuard<'static, ()>, Vec<Place>) {
        use crate::cache::redis::stand_in::{server, text};
        static ONE: std::sync::Mutex<()> = std::sync::Mutex::new(());
        let one = ONE.lock().held();
        let mut all: Vec<Place> = vec![("memory", Box::new(LiveHub::new), Box::new(|| ()))];
        #[cfg(feature = "sqlite")]
        {
            let db = Connection::open_memory().unwrap();
            let same = db.clone();
            let open = move || {
                let h = LiveHub::new();
                h.use_database(&same).unwrap();
                h
            };
            all.push(("a database", Box::new(open), Box::new(move || db.exec("DROP TABLE _lyn_live").unwrap())));
        }
        // One that does what REDIS_PUBLISH says, and a real one that runs it: `LYN_TEST_REDIS=127.0.0.1:6379`, as in CI
        let kept: std::sync::Mutex<(u64, Vec<(u64, String)>)> = Default::default();
        let small = server(move |args| {
            let mut g = kept.lock().unwrap();
            match args[..] {
                ["EVAL", REDIS_PUBLISH, "2", REDIS_SEQ, REDIS_EVENTS, e, "512", _, now] => {
                    g.0 = now.parse::<u64>().unwrap().max(g.0 + 1);
                    let n = g.0;
                    g.1.push((n, format!("{{\"seq\":{n},{}", &e[1..])));
                    let over = g.1.len().saturating_sub(512);
                    g.1.drain(..over);
                    format!(":{n}\r\n")
                }
                ["GET", REDIS_SEQ] => if g.0 > 0 { text(&g.0.to_string()) } else { "$-1\r\n".into() },
                ["ZRANGEBYSCORE", REDIS_EVENTS, from, "+inf"] => {
                    let found: Vec<String> = g.1.iter().filter(|e| e.0 > from[1..].parse().unwrap()).map(|e| text(&e.1)).collect();
                    format!("*{}\r\n{}", found.len(), found.concat())
                }
                ["ZREVRANGE", REDIS_EVENTS, "0", "511"] => format!("*{}\r\n{}", g.1.len(), g.1.iter().rev().map(|e| text(&e.1)).collect::<String>()),
                ["DEL", REDIS_SEQ, REDIS_EVENTS] => {
                    *g = Default::default();
                    ":2\r\n".into()
                }
                _ => format!("-ERR unknown command '{}'\r\n", args[0]),
            }
        });
        for (name, address) in [("Redis' stand-in", Some(small)), ("Redis", std::env::var("LYN_TEST_REDIS").ok())] {
            let Some(client) = address.map(RedisClient::new) else { continue };
            let same = client.clone();
            let open = move || {
                let h = LiveHub::new();
                h.use_redis(same.clone());
                h
            };
            let empty = move || drop(client.call(&["DEL", REDIS_SEQ, REDIS_EVENTS]).unwrap());
            empty();
            all.push((name, Box::new(open), Box::new(empty)));
        }
        (one, all)
    }

    /// An event is where the pages look for it, in whatever database the write was: once the write is there for good, and
    /// never when it was rolled back.
    #[cfg(feature = "sqlite")]
    #[test]
    fn a_write_in_any_database_is_heard_of() {
        let (_one, places) = places();
        for (name, start, lose) in places {
            for written_is_kept_here in [false, true] {
                let db = Connection::open_memory().unwrap();
                db.exec("CREATE TABLE orders (id INTEGER PRIMARY KEY)").unwrap();
                let h = start();
                if written_is_kept_here {
                    if name != "memory" {
                        continue;
                    }
                    h.use_database(&db).unwrap();
                }
                h.channel("*", |_, _| true);
                h.watch(&db, "Orders", "a");
                let events = h.inner.read().held().db.clone();
                let name = if written_is_kept_here { "the same database" } else { name };
                let write = "INSERT INTO orders DEFAULT VALUES";
                let mut seen = h.publish("a", Json::Null);
                let mut heard = |what: &str, n: usize| {
                    let (now, all) = follows(&h, seen);
                    assert_eq!(all, vec![r#"a {"table":"orders","event":"changed"}"#; n], "{name}: {what}");
                    assert_eq!(now > seen, n > 0, "{name}: {what}");
                    seen = now;
                };
                db.execute(write, &[]).unwrap();
                heard("a write", 1);
                for keep in [true, false] {
                    let r: Result<(), String> = db.transaction(true, |db| {
                        db.execute(write, &[])?;
                        db.transaction(true, |db| db.execute(write, &[]))?;
                        heard("a transaction that is still open", 0);
                        if keep { Ok(()) } else { Err("no".into()) }
                    });
                    assert_eq!(r.is_ok(), keep);
                    heard("the end of a transaction", usize::from(keep));
                    db.exec("BEGIN").unwrap();
                    db.query(&format!("{write} RETURNING id"), &[]).unwrap();
                    heard("a transaction begun by hand that is still open", 0);
                    db.exec(if keep { "COMMIT" } else { "ROLLBACK" }).unwrap();
                    heard("the end of a transaction begun by hand", usize::from(keep));
                }
                // What the app says itself in one is an event too, and no error
                db.exec("BEGIN").unwrap();
                assert_eq!(h.send("b", Json::Null).1, None, "{name}");
                db.exec("COMMIT").unwrap();
                seen = follows(&h, seen).0;
                // A transaction in the database with the events can't take back what happened in the other one
                let Some(events) = events.filter(|_| !written_is_kept_here) else { continue };
                let mut heard = |what: &str, n: usize| {
                    let (now, all) = follows(&h, seen);
                    assert_eq!(all.len(), n, "{name}: {what}: {all:?}");
                    seen = now;
                };
                for keep in [true, false] {
                    let _: Result<(), String> = events.transaction(true, |_| {
                        db.execute(write, &[])?;
                        if keep { Ok(()) } else { Err("no".into()) }
                    });
                    heard("a write to another database in a transaction of this one", 1);
                    events.exec("BEGIN").unwrap();
                    db.execute(write, &[]).unwrap();
                    events.exec(if keep { "COMMIT" } else { "ROLLBACK" }).unwrap();
                    heard("a write to another database in a transaction of this one begun by hand", 1);
                }
                let gone = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
                    events.transaction(true, |_| -> Result<(), String> {
                        db.execute(write, &[])?;
                        panic!("in a transaction");
                    })
                }));
                assert!(gone.is_err());
                heard("a write to another database before a panic", 1);
            }
            lose();
        }
    }

    fn follows(h: &LiveHub, since: u64) -> (u64, Vec<String>) {
        let r = h.handle_http(&Request::new("GET", format!("/_lyn/live?channels=a,b&since={since}").as_str()));
        let j = Json::parse(&r.body_string()).unwrap();
        let said = j["events"].as_array().unwrap().iter().map(|e| format!("{} {}", e["channel"].as_str().unwrap(), e["payload"].to_json_string())).collect();
        (j["cursor"].as_i64().unwrap() as u64, said)
    }

    /// A page that stays open while the server starts again, or while the database or Redis loses what it had, hears of what
    /// happens then: it asks for what came after the last number that it saw.
    #[test]
    fn numbers_never_start_over() {
        let (_one, places) = places();
        for (name, start, lose) in places {
            let hub = || {
                let h = start();
                h.channel("*", |_, _| true);
                h
            };
            let old = hub();
            let numbers: Vec<u64> = (0..5).map(|i| old.publish("a", Json::Int(i))).collect();
            assert!(numbers[0] > 0 && numbers.windows(2).all(|n| n[0] < n[1]), "{name}: {numbers:?}");
            let (seen, events) = follows(&old, 0);
            assert_eq!((seen, events.len()), (numbers[4], 5), "{name}");
            let listed = old.listing().events.unwrap();
            assert_eq!((listed.len(), &listed[0]), (5, &(seen as i64, "a".into(), "4".into())), "{name}");
            lose();
            while clock() <= seen {
                std::thread::sleep(std::time::Duration::from_millis(1));
            }
            let new = hub();
            new.publish("b", Json::from("news"));
            let (next, events) = follows(&new, seen);
            assert!(next > seen, "{name}: {next} after {seen}");
            // (a new process doesn't know what the old one's last events were: both channels may have news)
            assert_eq!(events, if name == "memory" { vec!["a null", "b null", "b \"news\""] } else { vec!["b \"news\""] }, "{name}");
            assert_eq!(follows(&new, next), (next, vec![]), "{name}: that is said once");
            lose();
        }
    }

    /// A page that was away for longer than the events are kept hears once of each of its channels.
    #[test]
    fn what_isnt_kept_any_more() {
        let (_one, places) = places();
        for (name, start, lose) in places {
            let h = start();
            h.channel("*", |_, _| true);
            let seen = h.publish("a", Json::Null);
            for i in 0..600 {
                h.publish("a", Json::Int(i));
            }
            let (next, events) = follows(&h, seen);
            assert!((514..=642).contains(&events.len()) && events[..2] == ["a null", "b null"] && events.last().unwrap() == "a 599", "{name}: {} {:?}", events.len(), &events[..3]);
            assert_eq!(follows(&h, next), (next, vec![]), "{name}");
            // One that begins has what is there, and nothing to make up for
            let all = follows(&h, 0).1;
            assert!((512..=640).contains(&all.len()) && !all.contains(&"b null".to_string()), "{name}: {:?}", &all[..3]);
            lose();
        }
    }
}
