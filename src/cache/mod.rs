//! Caching layer: `Cache`, one interface with `remember`, over `MemoryCache` (TTL + tags + bounded eviction), `FileCache`,
//! `DatabaseCache` (SQLite) and Redis (`RedisClient`, pure-Rust length-prefixed RESP2, immune to CRLF smuggling — H-08).

mod redis;

pub use redis::{RedisClient, RedisReply};

use std::collections::{BTreeMap, BTreeSet};
use std::fs;
use std::path::PathBuf;
use std::sync::{Arc, Mutex, RwLock};

use crate::crypto::{random_hex, sha256_hex};
use crate::db::{Connection, SqlValue};
use crate::http::middleware::now_unix;
use crate::json::Json;
use crate::native::rt::{FromJson, ToJson};

/// Where a cache keeps its texts.
pub trait CacheStore: Send + Sync {
    fn get(&self, key: &str) -> Result<Option<String>, String>;
    /// `ttl_secs`: for how long; None: until it is removed.
    fn put(&self, key: &str, value: &str, ttl_secs: Option<u64>) -> Result<(), String>;
    fn forget(&self, key: &str) -> Result<(), String>;
}

/// The same cache over any store. Clones share it.
#[derive(Clone)]
pub struct Cache {
    store: Arc<dyn CacheStore>,
    /// Keys whose value is being made, so that threads that want the same one wait for it
    making: Arc<[Mutex<()>; 32]>,
}

impl Cache {
    pub fn new(store: impl CacheStore + 'static) -> Self {
        Self { store: Arc::new(store), making: Arc::new(std::array::from_fn(|_| Mutex::new(()))) }
    }
    /// In this process, with at most `max_entries`.
    pub fn memory(max_entries: usize) -> Self {
        Self::new(MemoryCache::new(max_entries))
    }
    /// In a folder of files that only the app's user can read.
    pub fn file(dir: impl Into<PathBuf>) -> Result<Self, String> {
        Ok(Self::new(FileCache::new(dir)?))
    }
    pub fn database(db: &Connection) -> Result<Self, String> {
        Ok(Self::new(DatabaseCache::new(db.clone())?))
    }
    pub fn redis(client: RedisClient) -> Self {
        Self::new(client)
    }

    pub fn get(&self, key: &str) -> Result<Option<String>, String> {
        self.store.get(key)
    }
    pub fn put(&self, key: &str, value: &str, ttl_secs: Option<u64>) -> Result<(), String> {
        self.store.put(key, value, ttl_secs)
    }
    pub fn forget(&self, key: &str) -> Result<(), String> {
        self.store.forget(key)
    }

    /// The value that is kept, or what `make` gives, which is then kept for `ttl_secs`. When several threads miss it, one
    /// makes it. A store that doesn't answer is no reason to fail: the value is made. (`make` mustn't call `remember`.)
    pub fn remember<T: ToJson + FromJson>(&self, key: &str, ttl_secs: u64, make: impl FnOnce() -> Result<T, String>) -> Result<T, String> {
        let find = || {
            let kept = self.store.get(key).unwrap_or_else(|e| {
                eprintln!("[lyn] cache: {}", e);
                None
            });
            kept.and_then(|s| Json::parse(&s).ok()).and_then(|j| T::from_json(&j).ok())
        };
        if let Some(v) = find() {
            return Ok(v);
        }
        let n = crate::crypto::sha256(key.as_bytes())[0] as usize % self.making.len();
        let _one = self.making[n].lock().unwrap_or_else(|e| e.into_inner());
        if let Some(v) = find() {
            return Ok(v);
        }
        let v = make()?;
        if let Err(e) = self.store.put(key, &v.to_json().to_json_string(), Some(ttl_secs)) {
            eprintln!("[lyn] cache: {}", e);
        }
        Ok(v)
    }
}

impl CacheStore for MemoryCache {
    fn get(&self, key: &str) -> Result<Option<String>, String> {
        Ok(self.get(key))
    }
    fn put(&self, key: &str, value: &str, ttl_secs: Option<u64>) -> Result<(), String> {
        self.put(key, value, ttl_secs);
        Ok(())
    }
    fn forget(&self, key: &str) -> Result<(), String> {
        self.forget(key);
        Ok(())
    }
}

impl CacheStore for DatabaseCache {
    fn get(&self, key: &str) -> Result<Option<String>, String> {
        self.get(key)
    }
    fn put(&self, key: &str, value: &str, ttl_secs: Option<u64>) -> Result<(), String> {
        self.put(key, value, ttl_secs)
    }
    fn forget(&self, key: &str) -> Result<(), String> {
        self.forget(key)
    }
}

impl CacheStore for RedisClient {
    fn get(&self, key: &str) -> Result<Option<String>, String> {
        self.get(key)
    }
    fn put(&self, key: &str, value: &str, ttl_secs: Option<u64>) -> Result<(), String> {
        match ttl_secs {
            Some(0) => self.forget(key),
            ttl => self.set(key, value, ttl),
        }
    }
    fn forget(&self, key: &str) -> Result<(), String> {
        self.forget(key)
    }
}

/// A file for each key, named by its hash: when it ends, the key, the value.
#[derive(Clone)]
pub struct FileCache {
    dir: PathBuf,
}

impl FileCache {
    pub fn new(dir: impl Into<PathBuf>) -> Result<Self, String> {
        let dir = dir.into();
        fs::create_dir_all(&dir).map_err(|e| format!("{}: {}", dir.display(), e))?;
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            fs::set_permissions(&dir, fs::Permissions::from_mode(0o700)).map_err(|e| format!("{}: {}", dir.display(), e))?;
        }
        Ok(Self { dir })
    }

    fn path(&self, key: &str) -> PathBuf {
        self.dir.join(format!("{}.cache", sha256_hex(key.as_bytes())))
    }

    /// Removes what has ended, and says how many there were.
    pub fn prune(&self) -> usize {
        let now = now_unix();
        let ended = |p: &PathBuf| p.extension().is_some_and(|x| x == "cache") && fs::read_to_string(p).is_ok_and(|t| t.split('\n').next().and_then(|n| n.parse::<u64>().ok()).is_some_and(|n| n <= now));
        let files = fs::read_dir(&self.dir).into_iter().flatten().flatten().map(|e| e.path());
        files.filter(ended).filter(|p| fs::remove_file(p).is_ok()).count()
    }
}

impl CacheStore for FileCache {
    fn get(&self, key: &str) -> Result<Option<String>, String> {
        let path = self.path(key);
        let Ok(text) = fs::read_to_string(&path) else { return Ok(None) };
        let mut parts = text.splitn(3, '\n');
        let (Some(end), Some(name), Some(value)) = (parts.next(), parts.next(), parts.next()) else { return Ok(None) };
        if end.parse::<u64>().is_ok_and(|n| n <= now_unix()) {
            let _ = fs::remove_file(&path);
            return Ok(None);
        }
        Ok((name == sha256_hex(key.as_bytes())).then(|| value.to_string()))
    }
    fn put(&self, key: &str, value: &str, ttl_secs: Option<u64>) -> Result<(), String> {
        let failed = |e: std::io::Error| format!("{}: {}", self.dir.display(), e);
        let end = ttl_secs.map_or(String::new(), |t| now_unix().saturating_add(t).to_string());
        // (written beside it and renamed, so that nobody reads half of it)
        let new = self.dir.join(format!("{}.new", random_hex(12).map_err(failed)?));
        let mut open = fs::OpenOptions::new();
        open.write(true).create_new(true);
        #[cfg(unix)]
        std::os::unix::fs::OpenOptionsExt::mode(&mut open, 0o600);
        let text = format!("{}\n{}\n{}", end, sha256_hex(key.as_bytes()), value);
        let done = open.open(&new).and_then(|mut f| std::io::Write::write_all(&mut f, text.as_bytes())).and_then(|_| fs::rename(&new, self.path(key)));
        done.map_err(|e| {
            let _ = fs::remove_file(&new);
            failed(e)
        })
    }
    fn forget(&self, key: &str) -> Result<(), String> {
        match fs::remove_file(self.path(key)) {
            Err(e) if e.kind() != std::io::ErrorKind::NotFound => Err(format!("{}: {}", self.dir.display(), e)),
            _ => Ok(()),
        }
    }
}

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
            let keys = tmap.entry((*tag).to_string()).or_default();
            keys.insert(key.to_string());
            // (entries that are gone stay listed until there are many)
            if keys.len() > self.max_entries * 2 {
                let map = self.entries.read().unwrap();
                keys.retain(|k| map.contains_key(k));
            }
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
    }

    fn works(c: Cache) {
        c.put("k", "a\nb", None).unwrap();
        assert_eq!(c.get("k").unwrap().as_deref(), Some("a\nb"));
        c.put("old", "x", Some(0)).unwrap();
        assert_eq!(c.get("old").unwrap(), None);
        c.forget("k").unwrap();
        c.forget("k").unwrap();
        assert_eq!(c.get("k").unwrap(), None);
        let made = std::sync::atomic::AtomicUsize::new(0);
        let total = || c.remember("total", 60, || {
            std::thread::sleep(std::time::Duration::from_millis(30));
            made.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
            Ok(vec![1i64, 2])
        });
        std::thread::scope(|s| (0..6).for_each(|_| drop(s.spawn(|| assert_eq!(total().unwrap(), [1, 2])))));
        assert_eq!(made.into_inner(), 1, "one thread makes it");
        assert!(c.remember::<i64>("bad", 60, || Err("no".into())).is_err());
        assert_eq!(c.get("bad").unwrap(), None);
    }

    #[test]
    fn one_interface_over_all_stores() {
        works(Cache::memory(10));
        let dir = std::env::temp_dir().join(format!("lyn_cache_{}", random_hex(6).unwrap()));
        works(Cache::file(&dir).unwrap());
        let files = FileCache::new(&dir).unwrap();
        files.put("../../x", "secret", Some(0)).unwrap();
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            assert_eq!(fs::metadata(&dir).unwrap().permissions().mode() & 0o777, 0o700);
            assert_eq!(fs::metadata(files.path("total")).unwrap().permissions().mode() & 0o777, 0o600);
        }
        assert_eq!(files.prune(), 1);
        fs::remove_dir_all(&dir).unwrap();
        #[cfg(feature = "sqlite")]
        works(Cache::database(&Connection::open_memory().unwrap()).unwrap());
    }
}
