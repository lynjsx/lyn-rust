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

use crate::cache::RedisClient;
use crate::crypto::sha256_hex;
use crate::db::Connection;
use crate::http::outbound::{OutboundClient, OutboundRequest};
use crate::http::request::Request;
use crate::http::response::Response;
use crate::http::security::percent_encode_segment;
use crate::json::Json;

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
                next_seq: 1,
                events: Vec::new(),
                channel_guards: Vec::new(),
                watched_tables: BTreeMap::new(),
                transport: LiveTransport::Local,
            })),
        }
    }

    pub fn use_redis(&self, client: RedisClient) {
        self.inner.write().unwrap().transport = LiveTransport::Redis(client);
    }

    pub fn use_mercure(&self, hub_url: impl Into<String>, jwt: impl Into<String>, outbound: OutboundClient) {
        self.inner.write().unwrap().transport = LiveTransport::Mercure {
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
            .unwrap()
            .channel_guards
            .push((pattern.into(), Arc::new(guard)));
    }

    /// Automatically publishes a live invalidation event whenever `table` is mutated & committed in `db`.
    pub fn watch(&self, db: &Connection, table: impl Into<String>, channel: impl Into<String>) {
        let tbl = table.into();
        let ch = channel.into();
        self.inner.write().unwrap().watched_tables.insert(tbl.clone(), ch.clone());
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

    pub fn publish(&self, channel: &str, payload: Json) -> u64 {
        let (seq, transport) = {
            let mut g = self.inner.write().unwrap();
            let seq = g.next_seq;
            g.next_seq += 1;
            if g.events.len() >= MAX_HISTORY {
                g.events.remove(0);
            }
            g.events.push(LiveEvent {
                seq,
                channel: channel.to_string(),
                payload: payload.clone(),
            });
            (seq, g.transport.clone())
        };

        // Fan out to scale-out hub if configured
        match transport {
            LiveTransport::Local => {}
            LiveTransport::Redis(client) => {
                let mut env = Json::object();
                env.insert("seq", Json::Int(seq as i64));
                env.insert("channel", Json::from(channel));
                env.insert("payload", payload);
                let _ = client.publish(&format!("lyn:live:{}", channel), &env.to_json_string());
            }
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
                let _ = outbound.send(&req);
            }
        }
        seq
    }

    /// Evaluates channel authorization (deny-by-default — H-19).
    pub fn authorize(&self, req: &Request, channel: &str) -> bool {
        let guards = self.inner.read().unwrap().channel_guards.clone();
        for (pat, guard) in guards {
            if pattern_matches(&pat, channel) {
                return guard(req, channel);
            }
        }
        false // H-19: Deny by default!
    }

    pub fn stats_json(&self) -> Json {
        let g = self.inner.read().unwrap();
        let mut obj = Json::object();
        obj.insert("cursor", Json::Int(g.next_seq.saturating_sub(1) as i64));
        obj.insert("bufferedEvents", Json::Int(g.events.len() as i64));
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

        let (latest_cursor, matching): (u64, Vec<LiveEvent>) = {
            let g = self.inner.read().unwrap();
            let max_seq = g.next_seq.saturating_sub(1);
            let evs = g
                .events
                .iter()
                .filter(|e| e.seq > cursor && requested.iter().any(|ch| *ch == e.channel))
                .cloned()
                .collect();
            (max_seq, evs)
        };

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
            .unwrap()
            .entry(event.into())
            .or_default()
            .push(Arc::new(listener));
    }

    pub fn emit(&self, event: &str, payload: &Json) {
        let list = {
            let g = self.listeners.read().unwrap();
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
}
