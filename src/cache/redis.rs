//! A Redis client: RESP2 with a length before every value, so nothing in a value can become a command (H-08).

use std::io::{BufRead, BufReader, Read, Write};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use crate::http::security::percent_decode;
use crate::net::{self, Stream};
use crate::sync::Held;

/// What a command answers.
#[derive(Debug, Clone, PartialEq)]
pub enum RedisReply {
    Nil,
    Int(i64),
    Text(String),
    List(Vec<RedisReply>),
}

/// A Redis server: `127.0.0.1:6379`, or `redis://:password@host:6379/0`. `rediss://` is with TLS, and its certificate is
/// checked. Clones share their connections.
#[derive(Clone)]
pub struct RedisClient {
    pub addr: String,
    pub password: Option<String>,
    pub timeout_ms: u64,
    idle: Arc<Mutex<Vec<(Instant, Line)>>>,
}

type Line = BufReader<Stream>;

/// (a server ends connections that are idle for long, and then a command would fail)
const KEEP: Duration = Duration::from_secs(10);
const MOST_IDLE: usize = 8;
const MAX_TEXT: usize = 64 * 1024 * 1024;
const MAX_ITEMS: usize = 1_000_000;

impl std::fmt::Debug for RedisClient {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        let host = self.target().map_or("?".into(), |t| format!("{}:{}", t.host, t.port));
        write!(f, "RedisClient({})", host)
    }
}

struct Target {
    tls: bool,
    host: String,
    port: u16,
    user: Option<String>,
    password: Option<String>,
    db: Option<u32>,
}

impl RedisClient {
    pub fn new(addr: impl Into<String>) -> Self {
        Self { addr: addr.into(), password: None, timeout_ms: 3000, idle: Default::default() }
    }

    /// (an error doesn't have the address in it, as a password may be there)
    fn target(&self) -> Result<Target, String> {
        let (tls, rest) = match self.addr.split_once("://") {
            None => (false, self.addr.as_str()),
            Some(("redis", r)) => (false, r),
            Some(("rediss", r)) => (true, r),
            Some((other, _)) => return Err(format!("Redis: an address starts with redis:// or rediss://, not {}://", other)),
        };
        let (login, rest) = rest.rsplit_once('@').map_or((None, rest), |(l, r)| (Some(l), r));
        let (at, db) = rest.split_once('/').map_or((rest, ""), |(a, d)| (a, d));
        let (host, port) = match at.rsplit_once(':') {
            Some((h, p)) if !h.contains(':') || h.ends_with(']') => (h, p.parse().map_err(|_| "Redis: the port in the address isn't a number")?),
            _ => (at, 6379),
        };
        if host.is_empty() {
            return Err("Redis: the address has no host".into());
        }
        let db = match db.split('?').next().unwrap_or("") {
            "" => None,
            d => Some(d.parse().map_err(|_| "Redis: what follows / in the address is the number of a database")?),
        };
        let text = |s: &str| if s.is_empty() { Ok(None) } else { percent_decode(s).map(Some).ok_or("Redis: the user or password in the address isn't encoded as in URLs") };
        let (user, password) = match login {
            None => (None, None),
            Some(l) => {
                let (u, p) = l.split_once(':').unwrap_or(("", l));
                (text(u)?, text(p)?)
            }
        };
        Ok(Target { tls, host: host.into(), port, user, password: self.password.clone().or(password), db })
    }

    /// Encodes a Redis command as RESP2 bulk-string array (length-prefixed, safe against CR/LF in values).
    pub fn encode_resp2(args: &[&str]) -> Vec<u8> {
        let mut out = format!("*{}\r\n", args.len()).into_bytes();
        for arg in args {
            out.extend_from_slice(format!("${}\r\n", arg.len()).as_bytes());
            out.extend_from_slice(arg.as_bytes());
            out.extend_from_slice(b"\r\n");
        }
        out
    }

    fn connect(&self) -> Result<Line, String> {
        let t = self.target()?;
        let timeout = Duration::from_millis(self.timeout_ms.max(1));
        let open = if t.tls { net::connect_tls } else { net::connect };
        let mut line = BufReader::new(open(&t.host, t.port, timeout, false).map_err(|e| format!("Redis: {}", e))?);
        if let Some(p) = &t.password {
            let login = match &t.user {
                Some(u) => ask(&mut line, &["AUTH", u, p]),
                None => ask(&mut line, &["AUTH", p]),
            };
            login.map_err(Failed::text)?;
        }
        if let Some(db) = t.db {
            ask(&mut line, &["SELECT", &db.to_string()]).map_err(Failed::text)?;
        }
        Ok(line)
    }

    /// Any command, with any answer. One that fails isn't sent again, as it may have been done.
    pub fn call(&self, args: &[&str]) -> Result<RedisReply, String> {
        let kept = {
            let mut idle = self.idle.lock().held();
            idle.retain(|(since, _)| since.elapsed() < KEEP);
            idle.pop()
        };
        let mut line = match kept {
            Some((_, l)) => l,
            None => self.connect()?,
        };
        let reply = ask(&mut line, args);
        if !matches!(reply, Err(Failed::Line(_))) {
            let mut idle = self.idle.lock().held();
            if idle.len() < MOST_IDLE {
                idle.push((Instant::now(), line));
            }
        }
        reply.map_err(Failed::text)
    }

    /// A command that answers with one value, as text. (`call` also takes lists)
    pub fn command(&self, args: &[&str]) -> Result<String, String> {
        match self.call(args)? {
            RedisReply::Nil => Ok("__NULL__".into()),
            RedisReply::Int(n) => Ok(n.to_string()),
            RedisReply::Text(t) => Ok(t),
            RedisReply::List(_) => Err("This command answers with a list: use call()".into()),
        }
    }

    pub fn set(&self, key: &str, val: &str, ttl_secs: Option<u64>) -> Result<(), String> {
        match ttl_secs {
            Some(ttl) => self.call(&["SET", key, val, "EX", &ttl.to_string()])?,
            None => self.call(&["SET", key, val])?,
        };
        Ok(())
    }

    pub fn get(&self, key: &str) -> Result<Option<String>, String> {
        match self.call(&["GET", key])? {
            RedisReply::Text(t) => Ok(Some(t)),
            RedisReply::Nil => Ok(None),
            _ => Err("Redis: GET didn't answer with a text".into()),
        }
    }

    pub fn forget(&self, key: &str) -> Result<(), String> {
        self.call(&["DEL", key]).map(|_| ())
    }

    /// The keys that start with `prefix`, some at a time, for as long as `each` answers true.
    pub(super) fn scan(&self, prefix: &str, each: &mut dyn FnMut(Vec<String>) -> Result<bool, String>) -> Result<(), String> {
        let pattern: String = prefix.chars().flat_map(|c| matches!(c, '*' | '?' | '[' | ']' | '\\').then_some('\\').into_iter().chain([c])).chain(['*']).collect();
        let mut at = "0".to_string();
        loop {
            let RedisReply::List(mut reply) = self.call(&["SCAN", &at, "MATCH", &pattern, "COUNT", "500"])? else { return Err("Redis: SCAN gave no list".into()) };
            let (Some(RedisReply::List(keys)), Some(RedisReply::Text(next))) = (reply.pop(), reply.pop()) else { return Err("Redis: SCAN gave no list".into()) };
            let keys = keys.into_iter().filter_map(|k| if let RedisReply::Text(k) = k { Some(k) } else { None }).filter(|k| k.starts_with(prefix)).collect();
            if !each(keys)? || next == "0" {
                return Ok(());
            }
            at = next;
        }
    }

    pub fn publish(&self, channel: &str, payload: &str) -> Result<(), String> {
        self.call(&["PUBLISH", channel, payload]).map(|_| ())
    }

    /// Gives every message on a channel to `on_message`, until that says false or the connection ends (an error).
    /// `on_open` runs when the subscription stands.
    pub fn subscribe(&self, channel: &str, on_open: impl FnOnce(), mut on_message: impl FnMut(&str) -> bool) -> Result<(), String> {
        let mut line = self.connect()?;
        ask(&mut line, &["SUBSCRIBE", channel]).map_err(Failed::text)?;
        on_open();
        // It says something at least this often: the answer to a PING, when there is nothing else
        line.get_mut().set_timeout(Duration::from_secs(30));
        let mut asked = false;
        loop {
            let first = match line.fill_buf() {
                Ok([]) => return Err("Redis: the connection was ended".into()),
                Ok(_) => read_reply(&mut line, 0),
                Err(e) if e.kind() == std::io::ErrorKind::TimedOut && !asked => {
                    asked = true;
                    line.get_mut().write_all(&Self::encode_resp2(&["PING"])).map_err(|e| format!("Redis: {}", e))?;
                    continue;
                }
                Err(e) => return Err(format!("Redis: {}", e)),
            };
            asked = false;
            if let RedisReply::List(parts) = first.map_err(Failed::text)? {
                if let [RedisReply::Text(kind), _, RedisReply::Text(message)] = parts.as_slice() {
                    if kind == "message" && !on_message(message) {
                        return Ok(());
                    }
                }
            }
        }
    }
}

enum Failed {
    /// The server said no; the connection is as good as before
    Said(String),
    Line(String),
}

impl Failed {
    fn text(self) -> String {
        let (Failed::Said(s) | Failed::Line(s)) = self;
        format!("Redis: {}", s)
    }
}

impl From<std::io::Error> for Failed {
    fn from(e: std::io::Error) -> Self {
        Failed::Line(e.to_string())
    }
}

fn ask(line: &mut Line, args: &[&str]) -> Result<RedisReply, Failed> {
    line.get_mut().write_all(&RedisClient::encode_resp2(args))?;
    read_reply(line, 0)
}

fn read_reply(from: &mut impl BufRead, depth: usize) -> Result<RedisReply, Failed> {
    let broken = || Failed::Line("the server's answer makes no sense".into());
    let mut line = Vec::new();
    from.by_ref().take(64 * 1024).read_until(b'\n', &mut line)?;
    let Some(line) = line.strip_suffix(b"\r\n").filter(|l| !l.is_empty()) else { return Err(broken()) };
    let text = String::from_utf8_lossy(&line[1..]).into_owned();
    let size = |most: usize| match text.parse::<i64>() {
        Ok(-1) => Ok(None),
        Ok(n) if n >= 0 && n as usize <= most => Ok(Some(n as usize)),
        _ => Err(broken()),
    };
    match line[0] {
        b'+' => Ok(RedisReply::Text(text)),
        b'-' => Err(Failed::Said(text)),
        b':' => text.parse().map(RedisReply::Int).map_err(|_| broken()),
        b'$' => {
            let Some(n) = size(MAX_TEXT)? else { return Ok(RedisReply::Nil) };
            let mut all = Vec::new();
            from.by_ref().take(n as u64 + 2).read_to_end(&mut all)?;
            if all.len() != n + 2 || !all.ends_with(b"\r\n") {
                return Err(broken());
            }
            all.truncate(n);
            Ok(RedisReply::Text(String::from_utf8_lossy(&all).into_owned()))
        }
        b'*' => {
            let Some(n) = size(MAX_ITEMS)? else { return Ok(RedisReply::Nil) };
            if depth > 8 {
                return Err(broken());
            }
            let mut list = Vec::new();
            for _ in 0..n {
                // (an error in a list leaves the rest of it unread)
                list.push(read_reply(from, depth + 1).map_err(|e| match e {
                    Failed::Said(s) => Failed::Line(s),
                    e => e,
                })?);
            }
            Ok(RedisReply::List(list))
        }
        _ => Err(broken()),
    }
}

/// A server for tests that talks as Redis does, and answers what a function says.
#[cfg(test)]
pub(crate) mod stand_in {
    use std::io::{BufRead, BufReader, Read, Write};

    pub fn text(t: &str) -> String {
        format!("${}\r\n{}\r\n", t.len(), t)
    }

    /// Its address.
    pub fn server(answer: impl Fn(&[&str]) -> String + Send + Sync + 'static) -> String {
        let server = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
        let address = server.local_addr().unwrap().to_string();
        let answer = std::sync::Arc::new(answer);
        std::thread::spawn(move || {
            for line in server.incoming().flatten() {
                let answer = answer.clone();
                std::thread::spawn(move || {
                    let (mut to, mut from) = (line.try_clone().unwrap(), BufReader::new(line));
                    let number = |from: &mut BufReader<_>| {
                        let mut l = String::new();
                        from.read_line(&mut l).ok().filter(|n| *n > 1).map(|_| l[1..].trim().parse::<usize>().unwrap())
                    };
                    while let Some(n) = number(&mut from) {
                        let args: Vec<String> = (0..n).map(|_| {
                            let mut b = vec![0; number(&mut from).unwrap() + 2];
                            from.read_exact(&mut b).unwrap();
                            String::from_utf8(b[..b.len() - 2].to_vec()).unwrap()
                        }).collect();
                        let args: Vec<&str> = args.iter().map(String::as_str).collect();
                        if to.write_all(answer(&args).as_bytes()).is_err() {
                            return;
                        }
                    }
                });
            }
        });
        address
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn values_cant_become_commands() {
        let wire = RedisClient::encode_resp2(&["SET", "k", "line1\r\nFLUSHALL"]);
        assert_eq!(wire, b"*3\r\n$3\r\nSET\r\n$1\r\nk\r\n$15\r\nline1\r\nFLUSHALL\r\n");
    }

    #[test]
    fn addresses_have_all_there_is() {
        let t = RedisClient::new("rediss://app:p%40ss@cache.test:6380/2").target().unwrap();
        assert!(t.tls && t.host == "cache.test" && t.port == 6380 && t.db == Some(2));
        assert_eq!((t.user.as_deref(), t.password.as_deref()), (Some("app"), Some("p@ss")));
        let t = RedisClient::new("[::1]:6399").target().unwrap();
        assert!(!t.tls && t.host == "[::1]" && t.port == 6399);
        assert_eq!(RedisClient::new("localhost").target().unwrap().port, 6379);
        for bad in ["http://x", "redis://", "redis://h:x", "redis://h/x"] {
            assert!(RedisClient::new(bad).target().is_err(), "{bad}");
        }
        assert_eq!(format!("{:?}", RedisClient::new("redis://:hunter2@h")), "RedisClient(h:6379)");
    }

    #[test]
    fn reads_every_kind_of_answer() {
        let read = |s: &str| read_reply(&mut s.as_bytes(), 0).map_err(Failed::text);
        use RedisReply::*;
        assert_eq!(read("*3\r\n$1\r\na\r\n:7\r\n$-1\r\n").unwrap(), List(vec![Text("a".into()), Int(7), Nil]));
        assert_eq!(read("$4\r\na\r\nb\r\n").unwrap(), Text("a\r\nb".into()));
        assert_eq!(read("-ERR no\r\n").unwrap_err(), "Redis: ERR no");
        for bad in ["", "$5\r\nab\r\n", "$99999999999\r\n", "*-2\r\n", "?\r\n", "+half"] {
            assert!(read(bad).is_err(), "{bad:?}");
        }
        assert!(read(&"*1\r\n".repeat(50)).is_err());
    }
}
