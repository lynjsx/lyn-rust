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
    next_seq: u64,
    events: Vec<LiveEvent>,
    channel_guards: Vec<(String, ChannelGuard)>, // (pattern, guard)
    watched_tables: BTreeMap<String, String>,    // table -> channel
    transport: LiveTransport,
}

#[derive(Clone)]
pub struct LiveHub {
    inner: Arc<RwLock<LiveInner>>,
}

impl Default for LiveHub {
    fn default() -> Self {
        Self::new()
    }
}

impl LiveHub {
    pub fn new() -> Self {
        Self {
            inner: Arc::new(RwLock::new(LiveInner {
                db: None,
                next_seq: 1,
                events: Vec::new(),
                channel_guards: Vec::new(),
                watched_tables: BTreeMap::new(),
                transport: LiveTransport::Local,
            })),
        }
    }

    /// Keeps the events in the app's database, so that every process with this database tells of them: several servers, the
    /// queue's worker, services. An event that is published in a transaction counts when that is committed.
    pub fn use_database(&self, db: &Connection) -> Result<(), String> {
        db.exec("CREATE TABLE IF NOT EXISTS _lyn_live (id INTEGER PRIMARY KEY AUTOINCREMENT, channel TEXT NOT NULL, payload TEXT NOT NULL)")?;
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

    /// Automatically publishes a live invalidation event whenever `table` is mutated & committed in `db`.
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
                hub.publish(&ch, payload);
            }
        }));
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
            (_, Some(db)) => to_database(db, channel, &payload),
            _ => {
                let mut g = self.inner.write().held();
                let seq = g.next_seq;
                g.next_seq += 1;
                if g.events.len() >= MAX_HISTORY {
                    g.events.remove(0);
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

    /// The number of the newest event, and the events after `cursor`.
    fn after(&self, cursor: u64) -> Result<(u64, Vec<LiveEvent>), String> {
        let (db, redis) = {
            let g = self.inner.read().held();
            let redis = if let LiveTransport::Redis(c) = &g.transport { Some(c.clone()) } else { None };
            if g.db.is_none() && redis.is_none() {
                return Ok((g.next_seq.saturating_sub(1), g.events.iter().filter(|e| e.seq > cursor).cloned().collect()));
            }
            (g.db.clone(), redis)
        };
        let since = i64::try_from(cursor).unwrap_or(i64::MAX);
        // (the newest first: an event that comes in between is then in the list, and not passed over)
        if let Some(c) = redis {
            let newest = c.get(REDIS_SEQ)?.and_then(|n| n.parse().ok()).unwrap_or(0);
            let RedisReply::List(list) = c.call(&["ZRANGEBYSCORE", REDIS_EVENTS, &format!("({}", since), "+inf"])? else {
                return Err("Redis: ZRANGEBYSCORE didn't answer with a list".into());
            };
            let events: Vec<LiveEvent> = list.iter().filter_map(|e| if let RedisReply::Text(t) = e { event(t) } else { None }).collect();
            return Ok((events.last().map_or(newest, |e| e.seq.max(newest)), events));
        }
        let Some(db) = db else { return Err("there is nowhere to look".into()) };
        let number = |r: &crate::db::Row, k: &str| r.get(k).and_then(|v| v.as_i64()).unwrap_or(0) as u64;
        let newest = db.query("SELECT MAX(id) AS n FROM _lyn_live", &[])?.first().map_or(0, |r| number(r, "n"));
        let events: Vec<LiveEvent> = db
            .query("SELECT id, channel, payload FROM _lyn_live WHERE id > ? ORDER BY id", &[since.into()])?
            .iter()
            .map(|r| {
                let text = |k: &str| r.get(k).and_then(|v| v.as_str()).unwrap_or("");
                LiveEvent { seq: number(r, "id"), channel: text("channel").into(), payload: Json::parse(text("payload")).unwrap_or(Json::Null) }
            })
            .collect();
        Ok((events.last().map_or(newest, |e| e.seq.max(newest)), events))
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
        let (newest, events) = self.after(0).unwrap_or_default();
        let g = self.inner.read().held();
        let mut obj = Json::object();
        obj.insert("cursor", Json::Int(newest as i64));
        obj.insert("bufferedEvents", Json::Int(events.len() as i64));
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
        let cursor: u64 = req
            .query_param("cursor")
            .or_else(|| req.query_param("since"))
            .and_then(|s| s.parse().ok())
            .unwrap_or(0);
        let is_stream = req.query_param("stream").map(|v| v == "1" || v == "true").unwrap_or(false);

        let (latest_cursor, mut matching) = self.after(cursor).unwrap_or_else(|e| {
            // (the browser asks again from where it was)
            eprintln!("[lyn] live events can't be read: {}", e);
            (cursor, Vec::new())
        });
        matching.retain(|e| requested.iter().any(|ch| *ch == e.channel));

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
local e = '{\"seq\":' .. n .. ',' .. string.sub(ARGV[1], 2) \
redis.call('ZADD', KEYS[2], n, e) \
redis.call('ZREMRANGEBYRANK', KEYS[2], 0, -(tonumber(ARGV[2]) + 1)) \
redis.call('PUBLISH', ARGV[3], e) \
return n";

fn to_redis(client: &RedisClient, channel: &str, payload: &Json) -> Result<u64, String> {
    let mut e = Json::object();
    e.insert("channel", Json::from(channel));
    e.insert("payload", payload.clone());
    let to = format!("lyn:live:{}", channel);
    match client.call(&["EVAL", REDIS_PUBLISH, "2", REDIS_SEQ, REDIS_EVENTS, &e.to_json_string(), &MAX_HISTORY.to_string(), &to])? {
        RedisReply::Int(n) => Ok(n as u64),
        _ => Err("Redis: EVAL didn't answer with a number".into()),
    }
}

fn to_database(db: &Connection, channel: &str, payload: &Json) -> Result<u64, String> {
    let id = db.query("INSERT INTO _lyn_live (channel, payload) VALUES (?, ?) RETURNING id", &[channel.into(), payload.to_json_string().into()])?;
    let id = id.first().and_then(|r| r.get("id")).and_then(|v| v.as_i64()).unwrap_or(0);
    if id % 64 == 0 {
        db.execute("DELETE FROM _lyn_live WHERE id <= ?", &[(id - MAX_HISTORY as i64).into()])?;
    }
    Ok(id as u64)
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
                ["EVAL", REDIS_PUBLISH, "2", REDIS_SEQ, REDIS_EVENTS, e, "512", to] => {
                    assert!(to.starts_with("lyn:live:"));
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
        a.publish("orders", Json::Int(1));
        b.publish("orders", Json::Int(2));
        a.publish("other", Json::Int(3));
        assert_eq!((ask(&a, 0), ask(&b, 1)), ((3, vec![1, 2]), (3, vec![2])));
        assert_eq!(ask(&b, 3), (3, vec![]));
        // What is rolled back never happened
        let _ = db.transaction(true, |_| -> Result<(), String> {
            a.publish("orders", Json::Int(4));
            Err("no".into())
        });
        assert_eq!(ask(&b, 3), (3, vec![]));
        // A watched table, through either
        a.watch(&db, "things", "orders");
        db.exec("CREATE TABLE things (id INTEGER PRIMARY KEY)").unwrap();
        db.execute("INSERT INTO things DEFAULT VALUES", &[]).unwrap();
        let raw = b.handle_http(&Request::new("GET", "/_lyn/live?channels=orders&since=3")).body_string();
        assert!(raw.contains("things"), "{raw}");
        // Old events go, the numbers go on
        for n in 0..700 {
            a.publish("orders", Json::Int(n));
        }
        let kept = db.query("SELECT COUNT(*) AS n FROM _lyn_live", &[]).unwrap()[0]["n"].as_i64().unwrap();
        assert!((512..=576).contains(&kept), "{kept}");
        assert_eq!(ask(&b, 703).0, 704);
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

        let mut req_304 = Request::new("GET", "/_lyn/live?channels=orders.1&cursor=1");
        req_304.user_id = Some("u1".into());
        req_304.set_header("If-None-Match", etag);
        assert_eq!(hub.handle_http(&req_304).status, 304);

        // SSE mode (?stream=1)
        let mut req_sse = Request::new("GET", "/_lyn/live?channels=orders.1&cursor=0&stream=1");
        req_sse.user_id = Some("u1".into());
        let res_sse = hub.handle_http(&req_sse);
        assert_eq!(res_sse.status, 200);
        assert!(res_sse.header("Content-Type").unwrap().contains("text/event-stream"));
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
        for i in 0..600 {
            assert_eq!(hub.publish("a", Json::Int(i)), i as u64 + 1);
        }
        assert_eq!(hub.stats_json().to_json_string(), r#"{"cursor":600,"bufferedEvents":512,"channels":1,"watchedTables":0}"#);
        let ask = |channels: &str| hub.handle_http(&Request::new("GET", format!("/_lyn/live?channels={channels}&since=598").as_str()));
        assert_eq!(ask("a").body_string(), r#"{"cursor":600,"events":[{"seq":599,"channel":"a","payload":598},{"seq":600,"channel":"a","payload":599}]}"#);
        let names = |n: usize| (0..n).map(|i| format!("c{i}")).collect::<Vec<_>>().join(",");
        assert_eq!((ask(&names(32)).status, ask(&names(33)).status, ask("%20,,%20").status), (200, 400, 400));
        for since in ["-1", "x", "99999999999999999999", "18446744073709551615"] {
            let r = hub.handle_http(&Request::new("GET", format!("/_lyn/live?channels=b&since={since}").as_str()));
            assert_eq!((r.status, r.body_string()), (200, r#"{"cursor":600,"events":[]}"#.into()), "{since}");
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
        assert_eq!(hub.send("rooms/1 é&x", Json::from("a+b=c")), (1, None));
        assert_eq!(*got.lock().unwrap(), ["POST https://hub.example/.well-known/mercure Bearer a.b.c topic=rooms%2F1%20%C3%A9%26x&data=%22a%2Bb%3Dc%22"]);
        assert_eq!(hub.send("full", Json::Null), (2, Some("the Mercure hub answered with the status 401".into())));
        assert_eq!(hub.send("gone", Json::Null), (3, Some("the Mercure hub: no answer".into())));
        assert_eq!(hub.publish("gone", Json::Null), 4, "whoever publishes goes on");
        let of = |hub: &LiveHub| {
            let l = hub.listing();
            (l.transport, l.shared, l.events.map(|e| e.len()))
        };
        assert_eq!(of(&hub), ("mercure", false, Some(4)));
        #[cfg(feature = "sqlite")]
        {
            let db = Connection::open_memory().unwrap();
            hub.use_database(&db).unwrap();
            assert_eq!((hub.send("a", Json::Null), of(&hub), hub.is_shared()), ((1, None), ("mercure", true, Some(1)), true));
            db.exec("DROP TABLE _lyn_live").unwrap();
            let (n, why) = hub.send("full", Json::Null);
            assert!(n == 0 && why.is_some_and(|w| w.contains("no such table")), "what went wrong first");
        }
    }
}
