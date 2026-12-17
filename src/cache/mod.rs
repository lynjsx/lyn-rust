//! Caching layer: `MemoryCache` (TTL + tags + bounded eviction), `DatabaseCache` (SQLite),
//! and pure-Rust TCP length-prefixed RESP2 `RedisClient` (immune to CRLF smuggling — H-08).

use std::collections::{BTreeMap, BTreeSet};
use std::io::{BufRead, BufReader, Write};
use std::net::TcpStream;
use std::sync::{Arc, RwLock};
use std::time::Duration;

use crate::db::{Connection, SqlValue};
use crate::http::middleware::now_unix;

#[derive(Debug, Clone)]
struct CacheEntry {
    value: String,
    expires_at: Option<u64>,
}

#[derive(Clone)]
pub struct MemoryCache {
    entries: Arc<RwLock<BTreeMap<String, CacheEntry>>>,
    tags: Arc<RwLock<BTreeMap<String, BTreeSet<String>>>>,
    max_entries: usize,
}

impl Default for MemoryCache {
    fn default() -> Self {
        Self::new(10_000)
    }
}

impl MemoryCache {
    pub fn new(max_entries: usize) -> Self {
        Self {
            entries: Arc::new(RwLock::new(BTreeMap::new())),
            tags: Arc::new(RwLock::new(BTreeMap::new())),
            max_entries: max_entries.max(1),
        }
    }

    pub fn put(&self, key: &str, value: impl Into<String>, ttl_secs: Option<u64>) {
        let now = now_unix();
        let mut map = self.entries.write().unwrap();
        if map.len() >= self.max_entries && !map.contains_key(key) {
            map.retain(|_, e| e.expires_at.map(|ex| ex > now).unwrap_or(true));
            if map.len() >= self.max_entries {
                if let Some(first_k) = map.keys().next().cloned() {
                    map.remove(&first_k);
                }
            }
        }
        map.insert(
            key.to_string(),
            CacheEntry {
                value: value.into(),
                expires_at: ttl_secs.map(|t| now + t),
            },
        );
    }

    pub fn put_tagged(&self, tags: &[&str], key: &str, value: impl Into<String>, ttl_secs: Option<u64>) {
        self.put(key, value, ttl_secs);
        let mut tmap = self.tags.write().unwrap();
        for tag in tags {
            tmap.entry((*tag).to_string()).or_default().insert(key.to_string());
        }
    }

    pub fn get(&self, key: &str) -> Option<String> {
        let now = now_unix();
        let mut map = self.entries.write().unwrap();
        let entry = map.get(key)?;
        if let Some(exp) = entry.expires_at {
            if now >= exp {
                map.remove(key);
                return None;
            }
        }
        Some(entry.value.clone())
    }

    pub fn forget(&self, key: &str) {
        self.entries.write().unwrap().remove(key);
    }

    pub fn flush_tag(&self, tag: &str) -> usize {
        let keys = self.tags.write().unwrap().remove(tag).unwrap_or_default();
        let mut map = self.entries.write().unwrap();
        let mut removed = 0;
        for k in keys {
            if map.remove(&k).is_some() {
                removed += 1;
            }
        }
        removed
    }

    pub fn clear(&self) {
        self.entries.write().unwrap().clear();
        self.tags.write().unwrap().clear();
    }
}

/// SQLite-backed durable cache (`_lyn_cache`).
#[derive(Clone)]
pub struct DatabaseCache {
    db: Connection,
}

impl DatabaseCache {
    pub fn new(db: Connection) -> Result<Self, String> {
        db.exec("CREATE TABLE IF NOT EXISTS _lyn_cache (k TEXT PRIMARY KEY, v TEXT NOT NULL, expires_at INTEGER);")?;
        Ok(Self { db })
    }

    pub fn put(&self, key: &str, value: &str, ttl_secs: Option<u64>) -> Result<(), String> {
        let exp = ttl_secs.map(|t| SqlValue::Int((now_unix() + t) as i64)).unwrap_or(SqlValue::Null);
        self.db.execute(
            "INSERT INTO _lyn_cache (k, v, expires_at) VALUES (?, ?, ?) ON CONFLICT(k) DO UPDATE SET v = excluded.v, expires_at = excluded.expires_at",
            &[SqlValue::from(key), SqlValue::from(value), exp],
        )?;
        Ok(())
    }

    pub fn get(&self, key: &str) -> Result<Option<String>, String> {
        let rows = self.db.query("SELECT v, expires_at FROM _lyn_cache WHERE k = ?", &[SqlValue::from(key)])?;
        let Some(row) = rows.first() else { return Ok(None) };
        if let Some(SqlValue::Int(exp)) = row.get("expires_at") {
            if now_unix() as i64 >= *exp {
                let _ = self.forget(key);
                return Ok(None);
            }
        }
        Ok(match row.get("v") {
            Some(SqlValue::Text(s)) => Some(s.clone()),
            _ => None,
        })
    }

    pub fn forget(&self, key: &str) -> Result<(), String> {
        self.db.execute("DELETE FROM _lyn_cache WHERE k = ?", &[SqlValue::from(key)])?;
        Ok(())
    }
}

/// Pure-Rust TCP RESP2 Redis client using length-prefixed bulk strings (immune to CRLF smuggling — H-08).
#[derive(Debug, Clone)]
pub struct RedisClient {
    pub addr: String,
    pub password: Option<String>,
    pub timeout_ms: u64,
}

impl RedisClient {
    pub fn new(addr: impl Into<String>) -> Self {
        Self {
            addr: addr.into(),
            password: None,
            timeout_ms: 3000,
        }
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

    pub fn command(&self, args: &[&str]) -> Result<String, String> {
        let mut stream = TcpStream::connect(&self.addr).map_err(|e| format!("Redis connect failed: {}", e))?;
        let timeout = Duration::from_millis(self.timeout_ms);
        let _ = stream.set_read_timeout(Some(timeout));
        let _ = stream.set_write_timeout(Some(timeout));

        if let Some(pass) = &self.password {
            stream
                .write_all(&Self::encode_resp2(&["AUTH", pass]))
                .map_err(|e| e.to_string())?;
        }
        stream.write_all(&Self::encode_resp2(args)).map_err(|e| e.to_string())?;
        let _ = stream.flush();

        let mut reader = BufReader::new(stream);
        if self.password.is_some() {
            let _ = read_resp2(&mut reader)?;
        }
        read_resp2(&mut reader)
    }

    pub fn set(&self, key: &str, val: &str, ttl_secs: Option<u64>) -> Result<(), String> {
        if let Some(ttl) = ttl_secs {
            let t = ttl.to_string();
            let _ = self.command(&["SET", key, val, "EX", &t])?;
        } else {
            let _ = self.command(&["SET", key, val])?;
        }
        Ok(())
    }

    pub fn get(&self, key: &str) -> Result<Option<String>, String> {
        let r = self.command(&["GET", key])?;
        if r == "__NULL__" { Ok(None) } else { Ok(Some(r)) }
    }

    pub fn publish(&self, channel: &str, payload: &str) -> Result<(), String> {
        let _ = self.command(&["PUBLISH", channel, payload])?;
        Ok(())
    }
}

fn read_resp2<R: BufRead>(reader: &mut R) -> Result<String, String> {
    let mut line = String::new();
    reader.read_line(&mut line).map_err(|e| e.to_string())?;
    let trimmed = line.trim_end_matches(&['\r', '\n'][..]);
    if let Some(rest) = trimmed.strip_prefix('+') {
        return Ok(rest.to_string());
    }
    if let Some(rest) = trimmed.strip_prefix('-') {
        return Err(rest.to_string());
    }
    if let Some(rest) = trimmed.strip_prefix(':') {
        return Ok(rest.to_string());
    }
    if let Some(rest) = trimmed.strip_prefix('$') {
        let len: isize = rest.parse().map_err(|_| "Invalid RESP2 length".to_string())?;
        if len < 0 {
            return Ok("__NULL__".to_string());
        }
        let mut buf = vec![0u8; len as usize];
        reader.read_exact(&mut buf).map_err(|e| e.to_string())?;
        let mut crlf = [0u8; 2];
        let _ = reader.read_exact(&mut crlf);
        return Ok(String::from_utf8_lossy(&buf).into_owned());
    }
    Ok(trimmed.to_string())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn memory_cache_tags_and_resp2_encoding() {
        let c = MemoryCache::new(100);
        c.put_tagged(&["products"], "sku:1", "Matcha", Some(60));
        c.put_tagged(&["products"], "sku:2", "Sencha", Some(60));
        assert_eq!(c.get("sku:1").as_deref(), Some("Matcha"));
        assert_eq!(c.flush_tag("products"), 2);
        assert!(c.get("sku:1").is_none());

        let wire = RedisClient::encode_resp2(&["SET", "k", "line1\r\nFLUSHALL"]);
        let s = String::from_utf8(wire).unwrap();
        assert!(s.starts_with("*3\r\n$3\r\nSET\r\n$1\r\nk\r\n$15\r\nline1\r\nFLUSHALL\r\n"));
    }
}
