# Live Updates

`live("channel", load())` is a state that every open page loads again when something happens on the channel. `publish("channel")` on the server says that it did:

```rust
// app/boot.rs
use std::sync::OnceLock;
use lyn::db::Connection;

static DB: OnceLock<Connection> = OnceLock::new();

pub fn db() -> &'static Connection {
    DB.get().expect("setup() opens the database")
}

pub fn setup(s: &mut lyn::Setup) -> Result<(), String> {
    let db = s.open_db()?;
    db.exec("CREATE TABLE IF NOT EXISTS messages (id INTEGER PRIMARY KEY, room TEXT NOT NULL, body TEXT NOT NULL)")?;
    let _ = DB.set(db);
    Ok(())
}
```

```rust
// ui/pages/chat.lynrs
use crate::bootstrap::db;

#[derive(Clone)]
pub struct ChatMessage {
    pub id: i64,
    pub body: String,
}

pub fn messages(room: &str) -> Vec<ChatMessage> {
    db().select("SELECT id, body FROM messages WHERE room = ? ORDER BY id DESC LIMIT 50", &[room.into()]).unwrap_or_default()
}

pub fn say(room: &str, body: &str) -> Result<(), RpcError> {
    if body.trim().is_empty() { return Err(RpcError::bad_request("Say something")); }
    db().execute("INSERT INTO messages (room, body) VALUES (?, ?)", &[room.into(), body.trim().into()])?;
    publish(&format!("room:{room}"));
    Ok(())
}

#[route("GET", "/chat/{room}")]
pub fn Chat(room: &str) -> Node {
    let mut list: Vec<ChatMessage> = live(format!("room:{room}"), messages(room));
    let mut draft = state("");
    let mut error = state("");

    return (
        <main>
            <form onSubmit={|e| {
                e.prevent_default();
                match say(room, draft) {
                    Ok(_) => { draft = ""; error = ""; list = messages(room); }
                    Err(e) => error = e,
                }
            }}>
                <input value={draft} onInput={|e| draft = e.target.value} />
                <button>Say</button>
            </form>
            <p class="error">{error}</p>
            <ul>{list.iter().map(|m| <li key={m.id}>{m.body}</li>)}</ul>
        </main>
    );
}
```

Open the page twice and say something: it appears in both.

- The second argument is a call of a function of yours and nothing around it (`LYNRS015` otherwise). It returns the value itself, not a `Result`. The server calls it when it renders the page; the browser calls it again, with the same arguments, as a
  [server function](components.md#server-functions) after each event.
- The channel is a text in quotes, or a `format!` as here, so that only those in this room ask again. Neither the channel nor the arguments can depend on state.
- Otherwise it is a state: a handler can give it a value too, as above, so that the writer doesn't have to wait.

## How fast it is

The browser asks the server whether something happened: after 1.5 seconds, then after 3, 5 and every 10 seconds while nothing does. An event brings it back to the short waits. A change thus takes
up to ten seconds to appear on a page where nothing happened for a while, and one or two on a lively one. Tabs of one browser share what they learn, and a hidden tab doesn't ask.

Only the fact travels on the channel, so each event costs one call of your function for each open page. There are no WebSockets and no server-sent events.

## When the database changes

Instead of calling `publish` after each write, watch the table, in the setup file:

```rust
// in setup()
let db = lyn::db::Connection::open_memory()?; // the app's connection
s.live.watch(&db, "messages", "messages");    // table, channel
```

Every statement through this connection, or a clone, that changes a row of the table then publishes, however it is written (`REPLACE`, `WITH ... DELETE` and `INSERT ... RETURNING` too). Inside a
transaction, also one begun with your own `BEGIN`, that is once it is committed, and never after a rollback. A statement that changes no row publishes nothing, and changes by other programs aren't seen.

`publish("messages")` can be called from any Rust code in the app: server functions, endpoints, [jobs](queue-and-schedule.md), threads. In a transaction it counts at once, unless the events are kept in that
same database: `db.after_commit(|| ...)` around it [waits for the commit](database.md#transactions).

A change while a page is being made isn't lost: the page asks for what came after it was begun. When Redis doesn't answer at that moment, the page is made all the same.

## Who may listen

Who may call the function may hear that there is news: its guards count for the channel too. The channel tells only that something happened, so protect the function:

```rust
// ui/pages/orders.lynrs
#[auth]
pub fn open_orders() -> i64 {
    3
}

#[auth(redirect = "/login")]
pub fn OrdersPage() -> Node {
    let mut n = live("orders", open_orders());
    return (<p>{n} open orders</p>);
}
```

For a finer rule, such as who is in a room, write one in the setup file. It comes before the guards:

```rust
// in setup()
s.live.channel("room:*", |req, channel| req.user_id.is_some() && channel != "room:staff");
```

`s.live.publish("team.1", json)` sends a value along, for programs that ask for it. Names that no component and no such rule has are closed. `GET /_lyn/live?channels=team.1&since=0` gives the events, for a program that asks:

```json
{"cursor":1798761600123,"events":[{"seq":1798761600123,"channel":"team.1","payload":{"text":"hello"}}]}
```

It asks again with the `cursor` as `since`. The number of an event is higher than that of the one before, and at least the clock's milliseconds. So the numbers go on when the server starts again, and pages that are open then hear of
what happens next. When something may have been missed (more happened than the 512 events that are kept, or they were in the memory of a process that has ended), the answer begins with an event for each of the channels whose
payload is `null`: pages load their values again.

## Several processes

With `s.open_db()`, the last 512 events are in the app's database (the table `_lyn_live`). So a page hears of what happens in every process that uses the same file: another server, `lynrs queue:work`, a [service](microservices.md).
An event that is published in a transaction counts when that is committed.

Servers on several computers can share the events in Redis instead:

```rust
// in setup()
use lyn::cache::RedisClient;
s.live.use_redis(RedisClient::new(s.env.get_or("REDIS_URL", "redis://127.0.0.1:6379")));
```

Each event is also sent to the Redis channel `lyn:live:<name>`, for other programs. A script numbers, stores and sends it in one step: a Redis user whose rights are limited needs `+eval`. Without a database and Redis, events are in the memory of the process. When the database or Redis can't be reached, pages hear nothing until it is back; the output says why.

While you develop, [Studio](studio.md#activity) shows the channels and the last events with what they carry, and publishes one to try a page with.

## Common mistakes

| What you see | Cause |
| --- | --- |
| The other page doesn't change | It can take ten seconds. Then: was `publish` called, with the same name? |
| `the value of live() comes from a function of yours` | The second argument must be a call: `live("orders", open_orders())` |
| `live refresh messages` with an error in the console | Your function failed, for example because the visitor has signed out |
