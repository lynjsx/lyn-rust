//! Caching layer: `Cache`, one interface with `remember`, over `MemoryCache` (TTL + tags + bounded eviction), `FileCache`,
//! `DatabaseCache` (SQLite) and Redis (`RedisClient`, pure-Rust length-prefixed RESP2, immune to CRLF smuggling — H-08).

pub(crate) mod redis;

pub use redis::{RedisClient, RedisReply};

use std::collections::{BTreeMap, BTreeSet};
use std::fs;
use std::path::PathBuf;
use std::sync::{Arc, Mutex, RwLock, Weak};

use crate::crypto::{random_hex, sha256_hex};
use crate::db::{Connection, SqlValue};
use crate::http::middleware::{in_secs, now_unix};
use crate::json::Json;
use crate::native::rt::{FromJson, ToJson};
use crate::sync::Held;

/// What Studio shows of a cached value: its key, never the value itself, which may be what one visitor saw.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct CacheItem {
    pub key: String,
    pub bytes: usize,
    /// In Unix seconds; None: until it is removed
    pub expires_at: Option<u64>,
}

/// Where a cache keeps its texts.
pub trait CacheStore: Send + Sync {
    fn get(&self, key: &str) -> Result<Option<String>, String>;
    /// `ttl_secs`: for how long; None: until it is removed.
    fn put(&self, key: &str, value: &str, ttl_secs: Option<u64>) -> Result<(), String>;
    fn forget(&self, key: &str) -> Result<(), String>;
    /// How Studio calls the store.
    fn name(&self) -> &'static str {
        "CacheStore"
    }
    /// Up to `limit` of what is kept. None: the store can't say.
    fn items(&self, _limit: usize) -> Result<Option<Vec<CacheItem>>, String> {
        Ok(None)
    }
    /// Removes everything that is kept.
    fn flush(&self) -> Result<(), String> {
        Err("This store can't be emptied".into())
    }
}

/// The store of the latest cache of this process, for Studio when the app's setup names none.
static LATEST: Mutex<Option<Weak<dyn CacheStore>>> = Mutex::new(None);

/// The same cache over any store. Clones share it.
#[derive(Clone)]
pub struct Cache {
    store: Arc<dyn CacheStore>,
    /// Keys whose value is being made, so that threads that want the same one wait for it
    making: Arc<[Mutex<()>; 32]>,
}

impl Cache {
    pub fn new(store: impl CacheStore + 'static) -> Self {
        let store: Arc<dyn CacheStore> = Arc::new(store);
        *LATEST.lock().held() = Some(Arc::downgrade(&store));
        Self::over(store)
    }
    fn over(store: Arc<dyn CacheStore>) -> Self {
        Self { store, making: Arc::new(std::array::from_fn(|_| Mutex::new(()))) }
    }
    /// The cache that this process made last, if it still has it.
    pub(crate) fn latest() -> Option<Self> {
        LATEST.lock().held().as_ref()?.upgrade().map(Self::over)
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
    /// Redis with a text before every key, like `shop:cache:`: then Studio can list and empty this cache alone.
    pub fn redis_named(client: RedisClient, prefix: impl Into<String>) -> Result<Self, String> {
        let prefix = prefix.into();
        if prefix.trim().is_empty() {
            return Err("redis_named() needs a text for before the keys, like \"shop:cache:\"".into());
        }
        Ok(Self::new(NamedRedis { client, prefix }))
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
    /// Removes everything that is kept.
    pub fn flush(&self) -> Result<(), String> {
        self.store.flush()
    }
    /// Up to `limit` of the keys, with sizes and when they end. None: the store can't say.
    pub fn items(&self, limit: usize) -> Result<Option<Vec<CacheItem>>, String> {
        self.store.items(limit)
    }
    pub fn store_name(&self) -> &'static str {
        self.store.name()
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
        let _one = self.making[n].lock().held();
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
    fn name(&self) -> &'static str {
        "MemoryCache"
    }
    fn items(&self, limit: usize) -> Result<Option<Vec<CacheItem>>, String> {
        let now = now_unix();
        let map = self.entries.read().held();
        let kept = map.iter().filter(|(_, e)| e.expires_at.is_none_or(|x| x > now)).take(limit);
        Ok(Some(kept.map(|(k, e)| CacheItem { key: k.clone(), bytes: e.value.len(), expires_at: e.expires_at }).collect()))
    }
    fn flush(&self) -> Result<(), String> {
        self.clear();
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
    fn name(&self) -> &'static str {
        "DatabaseCache"
    }
    fn items(&self, limit: usize) -> Result<Option<Vec<CacheItem>>, String> {
        let rows = self.db.query(
            "SELECT k, length(CAST(v AS BLOB)) AS n, expires_at FROM _lyn_cache WHERE expires_at IS NULL OR expires_at > ? ORDER BY k LIMIT ?",
            &[SqlValue::Int(now_unix() as i64), SqlValue::Int(limit as i64)],
        )?;
        let int = |r: &crate::db::Row, k: &str| r.get(k).and_then(SqlValue::as_i64);
        Ok(Some(rows.iter().filter_map(|r| Some(CacheItem { key: r.get("k")?.as_str()?.to_string(), bytes: int(r, "n")? as usize, expires_at: int(r, "expires_at").map(|n| n as u64) })).collect()))
    }
    fn flush(&self) -> Result<(), String> {
        self.db.execute("DELETE FROM _lyn_cache", &[]).map(|_| ())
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
    fn name(&self) -> &'static str {
        "Redis"
    }
    fn items(&self, limit: usize) -> Result<Option<Vec<CacheItem>>, String> {
        redis_items(self, "", limit).map(Some)
    }
    /// (its keys can't be told from what else is in the database)
    fn flush(&self) -> Result<(), String> {
        Err("This cache shares its Redis database with everything else there. Give it names of its own with Cache::redis_named(client, \"app:\"), or forget its keys one by one".into())
    }
}

/// Redis, with a text before every key, so that this cache can be told from what else is in the database.
struct NamedRedis {
    client: RedisClient,
    prefix: String,
}

impl NamedRedis {
    fn full(&self, key: &str) -> String {
        format!("{}{}", self.prefix, key)
    }
}

impl CacheStore for NamedRedis {
    fn get(&self, key: &str) -> Result<Option<String>, String> {
        self.client.get(&self.full(key))
    }
    fn put(&self, key: &str, value: &str, ttl_secs: Option<u64>) -> Result<(), String> {
        CacheStore::put(&self.client, &self.full(key), value, ttl_secs)
    }
    fn forget(&self, key: &str) -> Result<(), String> {
        self.client.forget(&self.full(key))
    }
    fn name(&self) -> &'static str {
        "Redis"
    }
    fn items(&self, limit: usize) -> Result<Option<Vec<CacheItem>>, String> {
        redis_items(&self.client, &self.prefix, limit).map(Some)
    }
    fn flush(&self) -> Result<(), String> {
        self.client.scan(&self.prefix, &mut |keys| {
            keys.iter().try_for_each(|k| self.client.forget(k))?;
            Ok(true)
        })
    }
}

/// The texts whose keys start with `prefix`. (A list or a set of the app isn't a cached text)
fn redis_items(client: &RedisClient, prefix: &str, limit: usize) -> Result<Vec<CacheItem>, String> {
    let int = |r: RedisReply| if let RedisReply::Int(n) = r { n } else { 0 };
    // (SCAN may give a key more than once)
    let mut found: BTreeMap<String, CacheItem> = BTreeMap::new();
    client.scan(prefix, &mut |keys| {
        for full in keys {
            if found.len() >= limit {
                return Ok(false);
            }
            if client.call(&["TYPE", full.as_str()])? != RedisReply::Text("string".into()) {
                continue;
            }
            let (left, bytes) = (int(client.call(&["TTL", full.as_str()])?), int(client.call(&["STRLEN", full.as_str()])?));
            // (-2: gone meanwhile)
            if left != -2 {
                let key = full[prefix.len()..].to_string();
                found.insert(full, CacheItem { key, bytes: bytes.max(0) as usize, expires_at: (left >= 0).then(|| now_unix() + left as u64) });
            }
        }
        Ok(true)
    })?;
    Ok(found.into_values().collect())
}

/// A file for each key, named by its hash: when it ends, the key (as a JSON text), the value.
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

    fn files(&self) -> Vec<PathBuf> {
        fs::read_dir(&self.dir).into_iter().flatten().flatten().map(|e| e.path()).filter(|p| p.extension().is_some_and(|x| x == "cache")).collect()
    }

    /// Removes what has ended, and says how many there were.
    pub fn prune(&self) -> usize {
        let now = now_unix();
        let ended = |p: &PathBuf| fs::read_to_string(p).is_ok_and(|t| t.split('\n').next().and_then(|n| n.parse::<u64>().ok()).is_some_and(|n| n <= now));
        self.files().into_iter().filter(ended).filter(|p| fs::remove_file(p).is_ok()).count()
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
        // (files of before 0.4 have the key's hash)
        Ok((name == Json::from(key).to_json_string() || name == sha256_hex(key.as_bytes())).then(|| value.to_string()))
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
        let text = format!("{}\n{}\n{}", end, Json::from(key).to_json_string(), value);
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
    fn name(&self) -> &'static str {
        "FileCache"
    }
    fn items(&self, limit: usize) -> Result<Option<Vec<CacheItem>>, String> {
        let now = now_unix();
        let mut found = Vec::new();
        for path in self.files() {
            let Ok(text) = fs::read_to_string(&path) else { continue };
            let mut parts = text.splitn(3, '\n');
            let (Some(end), Some(name), Some(value)) = (parts.next(), parts.next(), parts.next()) else { continue };
            let ends = end.parse::<u64>().ok();
            if let (Ok(Json::Str(key)), true) = (Json::parse(name), ends.is_none_or(|n| n > now)) {
                found.push(CacheItem { key, bytes: value.len(), expires_at: ends });
            }
        }
        found.sort_by(|a, b| a.key.cmp(&b.key));
        found.truncate(limit);
        Ok(Some(found))
    }
    fn flush(&self) -> Result<(), String> {
        for path in self.files() {
            fs::remove_file(&path).or_else(|e| if e.kind() == std::io::ErrorKind::NotFound { Ok(()) } else { Err(format!("{}: {}", path.display(), e)) })?;
        }
        Ok(())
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
        let mut map = self.entries.write().held();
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
                expires_at: ttl_secs.map(in_secs),
            },
        );
    }

    pub fn put_tagged(&self, tags: &[&str], key: &str, value: impl Into<String>, ttl_secs: Option<u64>) {
        self.put(key, value, ttl_secs);
        let mut tmap = self.tags.write().held();
        for tag in tags {
            let keys = tmap.entry((*tag).to_string()).or_default();
            keys.insert(key.to_string());
            // (entries that are gone stay listed until there are many)
            if keys.len() > self.max_entries * 2 {
                let map = self.entries.read().held();
                keys.retain(|k| map.contains_key(k));
            }
        }
    }

    pub fn get(&self, key: &str) -> Option<String> {
        let now = now_unix();
        let mut map = self.entries.write().held();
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
        self.entries.write().held().remove(key);
    }

    pub fn flush_tag(&self, tag: &str) -> usize {
        let keys = self.tags.write().held().remove(tag).unwrap_or_default();
        let mut map = self.entries.write().held();
        let mut removed = 0;
        for k in keys {
            if map.remove(&k).is_some() {
                removed += 1;
            }
        }
        removed
    }

    pub fn clear(&self) {
        self.entries.write().held().clear();
        self.tags.write().held().clear();
    }
}

/// SQLite-backed durable cache (`_lyn_cache`).
#[derive(Clone)]
pub struct DatabaseCache {
    db: Connection,
}

impl DatabaseCache {
    pub fn new(db: Connection) -> Result<Self, String> {
        db.prepare("cache", |db| db.exec("CREATE TABLE IF NOT EXISTS _lyn_cache (k TEXT PRIMARY KEY, v TEXT NOT NULL, expires_at INTEGER);"))?;
        Ok(Self { db })
    }

    pub fn put(&self, key: &str, value: &str, ttl_secs: Option<u64>) -> Result<(), String> {
        let exp = ttl_secs.map_or(SqlValue::Null, |t| SqlValue::Int(in_secs(t) as i64));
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
        // What Studio shows: keys, never values
        c.put("a \"b\"\nc", "123", None).unwrap();
        let items = c.items(10).unwrap().unwrap();
        assert_eq!(items.iter().map(|i| (i.key.as_str(), i.bytes, i.expires_at.is_some())).collect::<Vec<_>>(), [("a \"b\"\nc", 3, false), ("total", 5, true)]);
        assert_eq!(c.items(1).unwrap().unwrap().len(), 1);
        c.flush().unwrap();
        assert_eq!((c.items(10).unwrap().unwrap().len(), c.get("total").unwrap()), (0, None));
        c.put("total", "1", Some(9)).unwrap();
    }

    #[test]
    fn one_interface_over_all_stores() {
        works(Cache::memory(10));
        let temp = crate::temp::Temp::new("lyn_cache");
        let dir = temp.join("cache");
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
        // One that has ended goes when it is asked for, and another key's file isn't this key's
        files.put("ended", "x", Some(0)).unwrap();
        assert_eq!((CacheStore::get(&files, "ended").unwrap(), files.path("ended").exists()), (None, false));
        files.put("one", "x", None).unwrap();
        fs::rename(files.path("one"), files.path("two")).unwrap();
        assert_eq!(CacheStore::get(&files, "two").unwrap(), None);
        CacheStore::forget(&files, "two").unwrap();
        // One that can't be put there leaves nothing beside it
        fs::create_dir(files.path("taken")).unwrap();
        assert!(files.put("taken", "x", None).is_err());
        assert!(fs::read_dir(&dir).unwrap().flatten().all(|f| f.path().extension().is_some_and(|x| x == "cache")));
        #[cfg(feature = "sqlite")]
        works(Cache::database(&Connection::open_memory().unwrap()).unwrap());
        works(Cache::redis_named(RedisClient::new(redis()), "shop:[*]:").unwrap());
    }

    /// As much of a Redis server as a cache asks for: its address.
    fn redis() -> String {
        type Kept = (&'static str, String, i64);
        let all: Mutex<BTreeMap<String, Kept>> = Mutex::default();
        super::redis::stand_in::server(move |args| {
            let text = super::redis::stand_in::text;
            let mut all = all.lock().unwrap();
            match args[..] {
                ["SET", k, v] => { all.insert(k.into(), ("string", v.into(), -1)); "+OK\r\n".into() }
                ["SET", k, v, "EX", ttl] => { all.insert(k.into(), ("string", v.into(), ttl.parse().unwrap())); "+OK\r\n".into() }
                ["RPUSH", k, v] => { all.insert(k.into(), ("list", v.into(), -1)); ":1\r\n".into() }
                ["GET", k] => all.get(k).map_or("$-1\r\n".into(), |v| text(&v.1)),
                ["DEL", k] => format!(":{}\r\n", all.remove(k).is_some() as u8),
                ["TYPE", k] => format!("+{}\r\n", all.get(k).map_or("none", |v| v.0)),
                ["TTL", k] => format!(":{}\r\n", all.get(k).map_or(-2, |v| v.2)),
                ["STRLEN", k] => format!(":{}\r\n", all.get(k).map_or(0, |v| v.1.len())),
                // (one key at a time, and the last one twice, as SCAN may do)
                ["SCAN", at, "MATCH", pattern, "COUNT", _] => {
                    assert!(pattern.ends_with('*'));
                    let at: usize = at.parse().unwrap();
                    let key = all.keys().nth(at.min(all.len().max(1) - 1)).map_or("*0\r\n".into(), |k| format!("*1\r\n{}", text(k)));
                    format!("*2\r\n{}{}", text(&if at >= all.len() { 0 } else { at + 1 }.to_string()), key)
                }
                ["BROKEN"] => "*1\r\n+x\r\n".into(),
                _ => format!("-ERR unknown command '{}'\r\n", args[0]),
            }
        })
    }

    /// Studio lists and empties what is this cache's own, and nothing else that the app has in the same database.
    #[test]
    fn a_cache_with_others_in_one_redis() {
        let client = RedisClient::new(redis());
        client.set("session:7", "secret", None).unwrap();
        client.set("shop:é🫖", "a", Some(60)).unwrap();
        client.call(&["RPUSH", "shop:list", "x"]).unwrap();
        let named = Cache::redis_named(client.clone(), "shop:").unwrap();
        assert_eq!((named.store_name(), named.get("é🫖").unwrap().as_deref()), ("Redis", Some("a")));
        named.put("tea", "green", None).unwrap();
        assert_eq!(client.get("shop:tea").unwrap().as_deref(), Some("green"));
        let keys = |c: &Cache| c.items(9).unwrap().unwrap().into_iter().map(|i| (i.key, i.bytes, i.expires_at.is_some())).collect::<Vec<_>>();
        assert_eq!(keys(&named), [("tea".into(), 5, false), ("é🫖".into(), 1, true)], "a list isn't a cached text");
        named.forget("tea").unwrap();
        assert_eq!(client.get("shop:tea").unwrap(), None);
        // Without a name of its own, a cache can be listed but not emptied
        let all = Cache::redis(client.clone());
        assert_eq!((all.store_name(), keys(&all)), ("Redis", vec![("session:7".into(), 6, false), ("shop:é🫖".into(), 1, true)]));
        assert!(all.flush().unwrap_err().contains("redis_named"));
        named.flush().unwrap();
        assert_eq!((keys(&named).len(), client.get("session:7").unwrap().as_deref()), (0, Some("secret")));
        assert!(Cache::redis_named(client, " ").is_err(), "a name that names nothing");
        // A server that is away is said, not taken for an empty cache
        let away = Cache::redis_named(RedisClient::new("127.0.0.1:1"), "x:").unwrap();
        assert!(away.items(5).is_err() && away.flush().is_err() && away.get("x").is_err());
    }

    /// Of a full cache what is over goes first, and "for ever" isn't over at once.
    #[test]
    fn how_long_and_how_much_is_kept() {
        let c = MemoryCache::new(3);
        for (key, secs) in [("a", Some(u64::MAX)), ("b", Some(0)), ("c", None), ("d", Some(60))] {
            c.put_tagged(&["all"], key, key, secs);
        }
        let there = || ["a", "b", "c", "d", "e"].iter().filter(|k| c.get(k).is_some()).copied().collect::<String>();
        assert_eq!(there(), "acd");
        c.put("d", "again", None);
        assert_eq!(there(), "acd", "one that is there takes no other's place");
        c.put("e", "e", None);
        assert_eq!(there(), "cde");
        // (what has a tag is forgotten with the entries)
        for i in 0..20 {
            c.put_tagged(&["many"], &format!("k{i}"), "x", None);
        }
        assert!(c.tags.read().held()["many"].len() <= 7);
        assert!(c.flush_tag("many") <= 3 && c.flush_tag("many") == 0);
        #[cfg(feature = "sqlite")]
        {
            let c = Cache::database(&Connection::open_memory().unwrap()).unwrap();
            c.put("a", "1", Some(u64::MAX)).unwrap();
            assert_eq!((c.get("a").unwrap().as_deref(), c.items(1).unwrap().unwrap()[0].expires_at), (Some("1"), Some(i64::MAX as u64)));
        }
    }
}
