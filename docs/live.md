# Live Updates

`live("channel", load())` is a state that every open page loads again when something happens on the channel. `publish("channel")` on the server says that it did:

```rust
// setup.rs
use std::sync::OnceLock;
use lyn::db::Connection;

static DB: OnceLock<Connection> = OnceLock::new();

pub fn db() -> &'static Connection {
    DB.get().expect("setup() opens the database")
}

pub fn setup(s: &mut lyn::Setup) -> Result<(), String> {
    let db = Connection::open_sqlite("chat.db", true)?;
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
    let rows = db().query("SELECT id, body FROM messages WHERE room = ? ORDER BY id DESC LIMIT 50", &[room.into()]).unwrap_or_default();
    rows.iter().map(|r| ChatMessage { id: r["id"].as_i64().unwrap_or(0), body: r["body"].as_str().unwrap_or("").to_string() }).collect()
}

pub fn say(room: &str, body: &str) -> Result<(), String> {
    if body.trim().is_empty() { return Err("Say something".into()); }
    db().execute("INSERT INTO messages (room, body) VALUES (?, ?)", &[room.into(), body.trim().into()])?;
    publish("messages");
    Ok(())
}

#[route("GET", "/chat/{room}")]
pub fn Chat(room: &str) -> Node {
    let mut list: Vec<ChatMessage> = live("messages", messages(room));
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
- The channel is a text in quotes, the same for every visitor: `live(format!("room.{room}"), ...)` isn't possible. One channel for all rooms, as here, means that each open room asks again
  when anyone says something.
- The arguments can't depend on state.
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

Every `INSERT`, `UPDATE` and `DELETE` through this connection, or a clone, then publishes; inside a transaction, when it is committed. Changes by other programs aren't seen, nor are statements that
start otherwise, such as `WITH` or `REPLACE`.

`publish("messages")` can be called from any Rust code in the app: server functions, endpoints, [jobs](queue-and-schedule.md), threads.

## Who may listen

**Every channel that a component names is open to anyone**: whoever knows the name can ask when something happened on it, though not what. The data comes from your function, so that is what to
protect:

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

For values that your own code gives on a channel, there is the hub itself: `s.live.publish("jobs", json)` sends a payload, and `s.live.channel("team.*", |req, name| ...)` says who may hear it. Names that no component
and no such rule has are closed. `GET /_lyn/live?channels=team.1&since=0` gives the events, for a program that asks:

```json
{"cursor":4,"events":[{"seq":4,"channel":"team.1","payload":{"text":"hello"}}]}
```

A rule with the name of a `live()` channel has no effect: the channel is open already.

## One process

Events are in the memory of the process, the last 512 of them. With several processes, a page hears only of changes made in the one it asks. `s.live.use_redis(...)` sends events to Redis as well, for other programs
to read; other processes of the app don't listen there.

## Common mistakes

| What you see | Cause |
| --- | --- |
| The other page doesn't change | It can take ten seconds. Then: was `publish` called, with the same name? |
| `the value of live() comes from a function of yours` | The second argument must be a call: `live("orders", open_orders())` |
| `live refresh messages` with an error in the console | Your function failed, for example because the visitor has signed out |
