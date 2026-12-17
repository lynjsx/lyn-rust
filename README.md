# Lyn-Rust (`.lynrs`)

**Systems-grade Rust safety & speed meets full-stack JSX ergonomics.** A **zero-dependency** full-stack **Rust** framework for interactive web apps — no JavaScript framework, no bundler, and **no Node.js required** at runtime.

Full feature & security parity with **Lyn PHP (`phpeir`)**: reactive `.lynrs` components (0 bytes JS on static pages, fine-grained `lyn.js` hydration + tree-shaken `__pe.rust.*` helpers on islands), zero-`async`/`await` direct Server Functions (RPC), realtime `live()` subscriptions (DB write hooks, ETag 304, native SSE `?stream=1`, Redis RESP2, Mercure), durable SQLite job queue with live UI progress & owner-authorized guards, 5-field Cron Scheduler, multipart `UploadedFile` + hardened `LocalDisk` signed URLs + pure-Rust AWS SigV4 `S3Disk`, Mailer (`.lynrs` HTML emails, smuggling-hardened SMTP, Resend/Postmark/Mailgun APIs, `Mailer::fake()`), PBKDF2-HMAC-SHA256 Auth + OAuth 2.0 PKCE S256 + Fail-Closed Validation + **Granular RBAC Permission Objects** (7 `lyn_*` SQL tables), **Microservices `--split` Mode** with single-use replay-protected HMAC tokens, built-in **LSP 3.17 (`lynrs lsp`)**, `AppTester` & `BrowserSession`, **Application Admin Console (`/_lyn/admin`)** with 9 renderers & RFC-4180 CSV Import, and **Lyn Studio (`/_lyn/studio`)**.

```rust
pub fn add_to_cart(sku: &str, qty: i64) -> i64 {
    println!("{qty} of {sku}"); // on the server
    qty
}

#[route("GET", "/shop/{sku}")]
pub fn ProductPage(sku: &str) -> Node {
    let mut qty = state(1);
    let mut in_cart = state(0);
    let hint = if qty > 9 { "That is a lot of tea" } else { "" };

    return (
        <article class="card">
            <h2>{sku}</h2>
            <p>Quantity: {qty} {hint}</p>
            <button onClick={|| qty = max(1, qty - 1)}>-</button>
            <button onClick={|| qty += 1}>+</button>
            <button onClick={|| in_cart = add_to_cart(sku, qty)}>Add to cart</button>
            <p>{in_cart} in your cart</p>
        </article>
    );
}
```

## Quickstart

Requires **Rust 1.85+** (zero external Cargo dependencies; links system `libsqlite3` by default, or pass `--no-default-features` for 100% pure-Rust builds).

```bash
# Build lynrs CLI & run full test suite
cargo build --release
cargo test

# Scaffold a new app (presets: default fullstack, --minimal, --api, --saas)
cargo run -- new my-app
cd my-app

# Static-check .lynrs templates & inspect routes/RPCs/permissions
lynrs check
lynrs list

# Build the app, run it, and build it again on every change; with Studio (/_lyn/studio) and Admin (/_lyn/admin)
lynrs serve --port 8080

# One optimized program: dist/app
lynrs build
```

`lynrs` compiles your app with the sources of lyn-rust, so keep the checkout (it finds the one it was built in, or `LYN_RUST_ROOT`).

## How an App Runs

`lynrs serve` turns each `.lynrs` file into a `.rs` file with the same line numbers (`.lyn-cache/app/src`), builds them with `cargo` as one program, and runs it. Functions, types, constants and everything else in a file are your Rust, compiled as it is; markup becomes calls of `lyn::rt`, and event handlers and what depends on state also become JavaScript. A compile error is shown at its line of the `.lynrs` file, in the terminal and on the open page, while the last build keeps running.

- `pub` functions, structs, enums and constants of other `.lynrs` files are there without a `use`.
- A function that an event handler calls is a **server function**: `onClick={|| msg = shout("hey")}` runs `shout` on the server. Only functions that browser code of a page calls (or `live()` uses) can be called from outside; any other name is unknown to `POST /_lyn/rpc`, also a `pub` function, a helper or an `#[admin]` function. Parameters and results are numbers, `bool`, `String`, `Option`, `Vec`, maps, tuples, `Json`, and structs and enums (without data) of `.lynrs` files made of these; a `&Request` parameter gets the request. `Err(String)` is a message for the visitor, which `match half(n) { Ok(v) => ..., Err(e) => ... }` in a handler can read; any other error is logged and stays on the server.
- A page is a component with `#[route("GET", "/item/{id}")]`, or the one of a file in `ui/pages`. Its parameters are those of its address. `Page::title()`, `Page::head()`, `Page::redirect()`, `Page::path()` and `Page::query("q", "")` are about the page.
- `#[auth]`, `#[permission]` and `#[rate_limit]` run for pages, endpoints and server functions called by a browser, and a component whose `#[permission]` the visitor doesn't have renders nothing. Where an attribute would guard nothing it is an error (`LYNRS011`). A function with `#[admin]` is called by the Admin Console alone, for who it lets in (browser code that calls one is an error); at a `#[route]` of its own it answers the same people, unless it has a guard of its own. (Your own Rust calling a function is an ordinary call: guards are for calls from outside.)
- Your users, a database, middlewares: `"bootstrap": "setup.rs"` in `lyn.json` names a Rust file with `pub fn setup(s: &mut lyn::Setup) -> Result<(), String>`. `s.user(|req| ...)` says who is asking. Without it, whoever the Admin Console lets in is the one user.

The bundled example apps are different: their server functions are part of `lynrs` (`"demo"` in their `lyn.json`), and their markup uses some shorthands that aren't Rust.

## Conditions: `if`

An `if` that reads state works the way it reads. Locals computed from state are computed again in the browser, with the values given in branches and loops, and so is the markup the component returns, with its handlers:

```rust
pub fn Inbox(messages: &[Message]) -> Node {
    let mut unread = state(12);
    let mut open: Option<i64> = state(None);

    let mut label = "No messages";
    if unread > 9 { label = "Lots of messages"; } else if unread > 0 { label = "A few messages"; }

    if let Some(id) = open {
        return (<article><button onClick={|| open = None}>Back</button><p>Message {id}</p></article>);
    }
    return (
        <section>
            <h2>{label}</h2>
            <button onClick={|| unread = 0}>Mark as read</button>
            <ul>{messages.iter().map(|m| <li key={m.id} onClick={|| open = Some(m.id)}>{m.subject}</li>)}</ul>
        </section>
    );
}
```

`if`/`else`, `if let`, `let ... else`, `match`, `for`, `while`, early returns, an `if` or `match` at the end, markup in a local, and `Page::title()` in a branch all follow state. What the browser can't follow or run is an error at its line, never a page that stays as it was:

| Code that depends on state | Write instead |
| --- | --- |
| A function of yours on a value that changes: `let rows = search(&query);` (`LYNRS012`) | Call it in the event handler and keep the result in a state. |
| A method or a `std` function the browser doesn't have (`LYNRS012`) | Compute it on the server: in a `let` that reads no state, or a server function. |
| `return` in a loop, or a local changed one field at a time (`LYNRS014`) | Find what you look for first, then choose with `if`; give a local whole values with `=`. |
| A component tag in markup that is rendered again, or given a value that changes (`LYNRS013`) | Keep the tag where it always is and put the `if` inside the component, or write its markup there. |
| `7 / n` where the type isn't known, `{:?}`, `.collect()` without a type (`LYNRS012`) | Declare the type; use `{}`. |

The types of what a handler does are checked where the compiler knows them (a string for a number is an error), not by `rustc`: handlers only exist as JavaScript. Numbers there are exact up to 2^53, and don't overflow at the end of their type.

### What the Page of a Visitor Has

The server decides a condition that reads no state, once, and the browser gets the answer. A page has no value that only markup, handlers and titles its visitor can't come to need: not in `if is_admin { ... }` or after `if !is_admin { return ...; }`, not with state in the same condition (`if open && is_admin`, in either order), and not through locals that hold such conditions. A value whose condition the server can't work out (it depends on an item of a list, or on a closure) is the error `LYNRS014`: compute that condition in a `let` of its own.

What a page does have:

- the first value of each `state()`, `context()` and `live()` that something the visitor can come to reads, whole;
- of the server's values, what browser code reads: of a row in a list the fields it reads, but of every row. A row that is kept in a state, compared or passed to a server function is sent whole. A list whose rows are chosen by state is sent whole; choose on the server what a visitor may not have;
- the answers to the server's conditions (`true` or `false`), and the arithmetic with state: `if limit * n > 3 { note }` sends `limit` and `note` to everyone;
- the code of every handler and every branch, with the text and the literals in it, for everyone. Don't write a secret in markup, and check permissions again in the server functions handlers call.

A server value that only a branch on state shows (`{if open { day(created) } else { "" }}`) is computed when the page is rendered, whether it is open or not.

## Full-Stack Showcase Apps

```bash
cargo run -- serve examples/site --port 8080       # Kumo Tea & Craft storefront
cargo run -- serve examples/taskboard --port 8080  # Rust TaskBoard (DnD, CSV Import, --split)
cargo run -- serve examples/roster --port 8080     # ShiftGrid Hospital Roster
cargo run -- serve examples/coop --port 8080       # BayaniCoop Member Portal
```

Use them to look around; `tests/native_app` is an app written the way yours would be.

## Security & Hardening Baseline (H-01..H-35)

Lyn-Rust implements all 35 controls from the common Lyn hardening baseline (`feedback/hardening-baseline.md`), verified by `tests/hardening_baseline.rs` and `tests/e2e_server.rs`. Report security issues privately via [`SECURITY.md`](SECURITY.md).

Lyn-Rust is MIT licensed.
