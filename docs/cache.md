# Cache

Keep the result of slow work for a while. There are three caches, all with text as values:

| | Kept | Use it for |
| --- | --- | --- |
| `MemoryCache` | In this process, until it ends | Nearly everything |
| `DatabaseCache` | In a SQLite table | What should survive a restart |
| `RedisClient` | In Redis | What several processes share |

Make one in the [setup file](getting-started.md#the-setup-file):

```rust
// setup.rs
use std::sync::LazyLock;
use lyn::cache::MemoryCache;

static CACHE: LazyLock<MemoryCache> = LazyLock::new(|| MemoryCache::new(5_000));

pub fn cache() -> &'static MemoryCache {
    &CACHE
}

/// The value in the cache, or what `make` gives, kept for `seconds`.
pub fn remember(key: &str, seconds: u64, make: impl FnOnce() -> Result<String, String>) -> Result<String, String> {
    if let Some(v) = cache().get(key) {
        return Ok(v);
    }
    let v = make()?;
    cache().put(key, v.clone(), Some(seconds));
    Ok(v)
}

pub fn setup(_s: &mut lyn::Setup) -> Result<(), String> {
    Ok(())
}
```

```rust
// ui/pages/report.lynrs
use crate::bootstrap::{cache, remember};

fn slow_total() -> Result<String, String> {
    std::thread::sleep(std::time::Duration::from_millis(800));
    Ok("1250".to_string())
}

pub fn recount() -> Result<String, String> {
    cache().forget("report.total");
    remember("report.total", 600, slow_total)
}

pub fn Report() -> Node {
    let mut total = state(remember("report.total", 600, slow_total).unwrap_or_default());
    return (<main><p>Total: {total}</p><button onClick={|| total = recount()}>Count again</button></main>);
}
```

When several requests miss at the same moment, each does the work.

## MemoryCache

`MemoryCache::new(5_000)` keeps at most 5,000 entries. When it is full, expired ones go first, and then the first by key.

| | |
| --- | --- |
| `put(key, value, Some(60))` | For 60 seconds. `None`: until it is removed |
| `get(key)` | `Option<String>` |
| `forget(key)`, `clear()` | |
| `put_tagged(&["teas"], key, value, Some(60))` | With tags |
| `flush_tag("teas")` | Removes all entries with a tag; gives how many |

Clones share their entries. For a struct of a `.lynrs` file, store its JSON:

```rust
// ui/pages/teas.lynrs
use crate::bootstrap::cache;

#[derive(Clone)]
pub struct Tea {
    pub id: i64,
    pub name: String,
}

fn tea(id: i64) -> Tea {
    let key = format!("tea.{id}");
    if let Some(t) = cache().get(&key).and_then(|s| Json::parse(&s).ok()).and_then(|j| Tea::from_json(&j).ok()) {
        return t;
    }
    let t = Tea { id, name: format!("Tea {id}") }; // a slow query
    cache().put_tagged(&["teas"], &key, t.to_json().to_json_string(), Some(300));
    t
}

#[route("GET", "/teas/{id}")]
pub fn TeaPage(id: i64) -> Node {
    return (<h1>{tea(id).name}</h1>);
}
```

After a change, `cache().flush_tag("teas")` drops them all.

## DatabaseCache

```rust
// in setup()
use lyn::cache::DatabaseCache;
use lyn::db::Connection;

let cache = DatabaseCache::new(Connection::open_memory()?)?; // the app's connection: it makes the table _lyn_cache
cache.put("rate", "1.08", Some(3600))?;
assert_eq!(cache.get("rate")?.as_deref(), Some("1.08"));
cache.forget("rate")?;
```

An expired entry is removed when it is asked for, and otherwise stays in the table. There are no tags.

## Redis

```rust
// in setup()
use lyn::cache::RedisClient;

let mut redis = RedisClient::new("127.0.0.1:6379");
redis.password = s.env.get("REDIS_PASSWORD");
redis.set("rate", "1.08", Some(3600))?;
let rate = redis.get("rate")?;                  // Option<String>
let n = redis.command(&["INCR", "visits"])?;    // any command with one value as its answer, as text
```

Each call opens a connection of its own. There is no TLS, so keep Redis on the same machine or a private network. Commands that answer with a list, such as `KEYS`, and
subscriptions don't work. `redis.timeout_ms` is 3000.

## The browser's cache

Pages are sent with `Cache-Control: private, no-cache`, so that nobody gets another visitor's page. For an endpoint whose answer is the same for everyone, say
so yourself:

```rust
// ui/api/rates.lynrs
#[route("GET", "/api/rates")]
pub fn rates() -> Response {
    let mut res = Response::json(200, &Json::from(1.08));
    let _ = res.set_header("Cache-Control", "public, max-age=300");
    res
}
```
