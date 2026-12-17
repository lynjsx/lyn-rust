# Testing

Tests are Rust tests. Write them in `.lynrs` files, beside the code or in a file of their own, and run them with Cargo in the package that `lynrs` makes of the app:

```bash
lynrs cache
cargo test --manifest-path .lyn-cache/app/Cargo.toml
```

`lynrs cache` writes the package; run it again after each change, or leave `lynrs serve` running, which does the same. (`lynrs test` doesn't run tests yet: it is `lynrs check`.)

## Functions

```rust
// ui/actions/prices.lynrs
pub fn discount(cents: i64, percent: i64) -> Result<i64, String> {
    if !(0..=100).contains(&percent) { return Err("Between 0 and 100".into()); }
    Ok(cents - cents * percent / 100)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn takes_a_part_off() {
        assert_eq!(discount(1000, 25), Ok(750));
        assert!(discount(1000, 101).is_err());
    }
}
```

## Components

A component is a function that returns a `Node`, and `render()` gives its HTML:

```rust
// ui/components/price.lynrs
pub fn Price(cents: i64, sale: bool) -> Node {
    return (<b class={cx("price", { "sale": sale })}>{number_format(cents as f64 / 100.0, 2)}</b>);
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn shows_a_sale() {
        assert_eq!(Price(1250, true).render(), r#"<b class="price sale">12.50</b>"#);
    }
}
```

## The whole app

`AppTester` sends requests to the app without a network:

```rust
// setup.rs
use std::sync::{Mutex, OnceLock};
use lyn::db::Connection;
use lyn::mail::{Mailer, Message};

static DB: OnceLock<Connection> = OnceLock::new();
static MAILER: OnceLock<Mailer> = OnceLock::new();
static SENT: OnceLock<std::sync::Arc<Mutex<Vec<Message>>>> = OnceLock::new();

pub fn db() -> &'static Connection {
    DB.get().expect("setup() opens the database")
}

pub fn mailer() -> &'static Mailer {
    MAILER.get().expect("setup() makes the mailer")
}

/// The mail that tests would have sent.
pub fn sent() -> Vec<Message> {
    SENT.get().map(|s| s.lock().unwrap().clone()).unwrap_or_default()
}

pub fn setup(s: &mut lyn::Setup) -> Result<(), String> {
    let db = Connection::open_sqlite(if cfg!(test) { ":memory:" } else { "shop.db" }, true)?;
    db.exec("CREATE TABLE IF NOT EXISTS orders (id INTEGER PRIMARY KEY, user TEXT NOT NULL, item TEXT NOT NULL)")?;
    let _ = DB.set(db);
    let mailer = if cfg!(test) {
        let (fake, list) = Mailer::fake();
        let _ = SENT.set(list);
        fake
    } else {
        Mailer::log_to("storage/mail.log")
    };
    let _ = MAILER.set(mailer);
    s.user(|req| req.cookie("who").map(str::to_string)); // your own check
    Ok(())
}
```

```rust
// ui/pages/orders.lynrs
use crate::bootstrap::{db, mailer};
use lyn::mail::Message;

#[auth]
pub fn place_order(item: &str, req: &Request) -> Result<i64, String> {
    if item.is_empty() { return Err("What would you like?".into()); }
    let user = req.user_id.clone().or(req.cookie("who").map(str::to_string)).unwrap_or_default();
    let (_, id) = db().execute("INSERT INTO orders (user, item) VALUES (?, ?)", &[user.into(), item.into()])?;
    mailer().send(&Message::new("shop@example.com", "orders@example.com", "New order").text(item))?;
    Ok(id)
}

#[route("GET", "/orders")]
#[auth(redirect = "/login")]
pub fn Orders() -> Node {
    let mut item = state("");
    let mut message = state("");
    return (
        <main>
            <h1>Orders</h1>
            <input value={item} onInput={|e| item = e.target.value} />
            <button onClick={|| message = match place_order(item) { Ok(id) => format!("Order {id}"), Err(e) => e }}>Order</button>
            <p>{message}</p>
        </main>
    );
}

#[route("POST", "/api/import")]
pub fn import(list: UploadedFile) -> usize {
    String::from_utf8_lossy(&list.bytes).lines().count()
}
```

```rust
// ui/tests/app.lynrs
#[cfg(test)]
mod tests {
    use crate::bootstrap::sent;
    use lyn::testing::AppTester;
    use lyn::{App, Json};
    use std::path::Path;
    use std::sync::OnceLock;

    /// The app, set up once for all tests. Its folder is two above the package that Cargo tests.
    fn app() -> &'static App {
        static APP: OnceLock<App> = OnceLock::new();
        APP.get_or_init(|| lyn::rt::serve::build(&crate::SPEC, Path::new("../.."), false, None, "").expect("the app starts"))
    }

    #[test]
    fn orders_are_for_users() {
        let mut guest = AppTester::new(app());
        guest.get("/orders").assert_status(302).assert_header("Location", "/login");
        guest.rpc("place_order", vec![Json::from("tea")]).assert_status(401).assert_contains("Please sign in");

        let mut ann = AppTester::new(app()).acting_as("ann", "ann@example.com");
        ann.get("/orders").assert_ok().assert_contains("<h1>Orders</h1>");
        let placed = ann.rpc("place_order", vec![Json::from("tea")]);
        assert!(placed.assert_ok().json().get("result").and_then(Json::as_i64).is_some());
        ann.rpc("place_order", vec![Json::from("")]).assert_status(422).assert_contains("What would you like?");
        assert!(sent().iter().any(|m| m.subject == "New order"));
    }

    #[test]
    fn imports_a_list() {
        let res = AppTester::new(app()).post_multipart("/api/import", &[], &[("list", "list.txt", b"tea\nmug\n")]);
        res.assert_ok().assert_contains("2");
    }
}
```

| `AppTester` | |
| --- | --- |
| `get(path)`, `post_json(path, &json)`, `post_multipart(path, &fields, &files)` | Requests. Each file is `(field, file name, bytes)` |
| `rpc(function, args)` | Calls a server function as the browser does, with its guards |
| `live(&["orders"], 0)` | Asks for the events of [live](live.md) channels |
| `acting_as(id, email)` | Sets `req.user_id`, which guards look at first. Code that reads a session or a cookie doesn't see it: use `with_cookie`, or sign in with a request |
| `with_cookie(name, value)`, `with_header(name, value)` | For all requests. Cookies that the app sets are kept, and sent with the next request |
| `from_ip("203.0.113.5")` | Requests come from this computer otherwise |

| The answer | |
| --- | --- |
| `assert_status(404)`, `assert_ok()` | Show the body when they fail |
| `assert_contains(text)`, `assert_not_contains(text)`, `assert_header(name, value)` | |
| `status()`, `text()`, `json()` | To look yourself |

Things to know:

- Cargo runs tests in threads. They share the app and its database, so don't count on an empty table.
- A path without a folder, such as `shop.db`, is in `.lyn-cache/app` during tests.
- `lyn.json`, `public/` and `.env` are those of the app. When `.env` says `LYN_ENV=production`, so do the tests.
- `crate::SPEC` and `lyn::rt::serve::build` are what the app's own `main` uses. They may change in a later version.

## Mail

`Mailer::fake()` gives a mailer that sends nothing and the list of what it would have sent, as above.

## Other services

`OutboundClient::with_mock` answers requests without sending them. Give your code the client as a parameter:

```rust
// ui/actions/rates.lynrs
use lyn::http::{OutboundClient, OutboundRequest};

fn rate(client: &OutboundClient) -> Result<f64, String> {
    let res = client.send(&OutboundRequest::new("GET", "http://rates.internal/eur"))?;
    res.body_string().trim().parse().map_err(|_| "That was no number".to_string())
}

#[cfg(test)]
mod tests {
    use super::*;
    use lyn::http::OutboundResponse;

    #[test]
    fn reads_a_rate() {
        let client = OutboundClient::with_mock(|req| {
            assert!(req.url.ends_with("/eur"));
            Ok(OutboundResponse { status: 200, headers: vec![], body: b"1.08".to_vec() })
        });
        assert_eq!(rate(&client), Ok(1.08));
    }
}
```

## In the browser

What event handlers do isn't covered by these tests, as they are JavaScript. Run the app and drive it with a browser tool, such as Playwright:

```bash
lynrs build
./dist/app --port 4173 &
npx playwright test
```

`lyn::testing::BrowserSession` is a placeholder without a browser behind it.

## In CI

```yaml
      - run: lynrs check --format github
      - run: lynrs cache
      - run: cargo test --manifest-path .lyn-cache/app/Cargo.toml
```

with `lynrs` installed as in [Checking in CI](cli.md#checking-in-ci).
