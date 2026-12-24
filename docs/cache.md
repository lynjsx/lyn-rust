# Cache

Keep the result of slow work for a while. Make the cache in the [setup file](getting-started.md#the-setup-file):

```rust
// app/boot.rs
use std::sync::LazyLock;
use lyn::cache::Cache;

static CACHE: LazyLock<Cache> = LazyLock::new(|| Cache::memory(5_000));

pub fn cache() -> &'static Cache {
    &CACHE
}

pub fn setup(_s: &mut lyn::Setup) -> Result<(), String> {
    Ok(())
}
```

```rust
// ui/pages/report.lynrs
use crate::bootstrap::cache;

#[derive(Clone)]
pub struct Report {
    pub orders: i64,
    pub total: f64,
}

fn report() -> Result<Report, String> {
    cache().remember("report", 600, || {
        std::thread::sleep(std::time::Duration::from_millis(800)); // a slow query
        Ok(Report { orders: 12, total: 1250.0 })
    })
}

pub fn recount() -> Result<Report, String> {
    cache().forget("report")?;
    report()
}

pub fn ReportPage() -> Node {
    let mut r: Report = state(report().unwrap_or(Report { orders: 0, total: 0.0 }));
    return (<main><p>{r.orders} orders, {r.total}</p><button onClick={|| match recount() { Ok(n) => r = n, Err(_) => {} }}>Count again</button></main>);
}
```

`remember(key, seconds, make)` gives what is in the cache, or what `make` gives, and keeps that. When many requests miss at once, one does the work and the others wait for it (in this process).

| | Kept | Use it for |
| --- | --- | --- |
| `Cache::memory(5_000)` | In this process, until it ends | Nearly everything |
| `Cache::file("storage/cache")?` | In files that only the app's user can read | What should survive a restart |
| `Cache::database(&db)?` | In the table `_lyn_cache` | The same, with a database |
| `Cache::redis(RedisClient::new(url))` | In [Redis](#redis) | What several servers share |
| `Cache::new(yours)` | Where your `impl CacheStore` says | |

All have `get(key)?`, `put(key, text, Some(seconds))?` and `forget(key)?` as well. A value that can't be read any more, after its struct changed, is made again.

## MemoryCache

The store in memory by itself has tags too. `MemoryCache::new(5_000)` keeps at most 5,000 entries. When it is full, expired ones go first, and then the first by key.

| | |
| --- | --- |
| `put(key, value, Some(60))` | For 60 seconds. `None`: until it is removed |
| `get(key)` | `Option<String>` |
| `forget(key)`, `clear()` | |
| `put_tagged(&["teas"], key, value, Some(60))` | With tags |
| `flush_tag("teas")` | Removes all entries with a tag; gives how many |

```rust
// in setup()
use lyn::cache::MemoryCache;

let teas = MemoryCache::new(5_000);
teas.put_tagged(&["teas"], "tea.1", "Sencha", Some(300));
assert_eq!(teas.get("tea.1").as_deref(), Some("Sencha"));
assert_eq!(teas.flush_tag("teas"), 1);
```

Clones share their entries.

## Files and the database

An expired entry is removed when it is asked for, and otherwise stays. For files, `FileCache::new(folder)?.prune()` removes all expired ones, for a [task each night](queue-and-schedule.md).

## Redis

```rust
// in setup()
use lyn::cache::{Cache, RedisClient};

let redis = RedisClient::new(s.env.get_or("REDIS_URL", "redis://127.0.0.1:6379"));
let shared = Cache::redis(redis.clone());
if s.production {
    shared.put("rate", "1.08", Some(3600))?;
    let visits = redis.command(&["INCR", "visits"])?;   // any command with one value as its answer, as text
    println!("{visits} visits");
}
```

`rediss://user:password@cache.example.com:6380` uses TLS, with the [same checks](endpoints.md#calling-other-services) as HTTPS. **`redis://` sends everything in the open, the password too**: use it on this computer or a private network.

`redis.call(&["KEYS", "a*"])?` gives a `RedisReply`, for commands that answer with a list. Connections are kept and used again; `redis.timeout_ms` is 3000.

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
