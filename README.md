# Lyn-Rust (`.lynrs`)

**Systems-grade Rust safety & speed meets full-stack JSX ergonomics.** A **zero-dependency** full-stack **Rust** framework for interactive web apps — no JavaScript framework, no bundler, and **no Node.js required** at runtime.

Full feature & security parity with **Lyn PHP (`phpeir`)**: reactive `.lynrs` components (0 bytes JS on static pages, fine-grained `lyn.js` hydration + tree-shaken `__pe.rust.*` helpers on islands), zero-`async`/`await` direct Server Functions (RPC), realtime `live()` subscriptions (DB write hooks, ETag 304, native SSE `?stream=1`, Redis RESP2, Mercure), durable SQLite job queue with live UI progress & owner-authorized guards, 5-field Cron Scheduler, multipart `UploadedFile` + hardened `LocalDisk` signed URLs + pure-Rust AWS SigV4 `S3Disk`, Mailer (`.lynrs` HTML emails, smuggling-hardened SMTP, Resend/Postmark/Mailgun APIs, `Mailer::fake()`), PBKDF2-HMAC-SHA256 Auth + OAuth 2.0 PKCE S256 + Fail-Closed Validation + **Granular RBAC Permission Objects** (7 `lyn_*` SQL tables), **Microservices `--split` Mode** with single-use replay-protected HMAC tokens, built-in **LSP 3.17 (`lynrs lsp`)**, `AppTester` & `BrowserSession`, **Application Admin Console (`/_lyn/admin`)** with 9 renderers & RFC-4180 CSV Import, and **Lyn Studio (`/_lyn/studio`)**.

```rust
#[service("billing")]
pub fn add_to_cart(sku: &str, qty: i64) -> i64 {
    qty
}

#[route("GET", "/")]
#[permission("shop.view", label = "Browse Catalog", group = "Shop")]
pub fn ProductCard(sku: &str, name: &str) -> Node {
    let mut qty = state(1);
    let mut in_cart = state(0);

    return (
        <article class="card" permission="shop.view">
            <h2>{name}</h2>
            <p>Quantity: {qty}</p>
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

# Start live dev server + Studio (/_lyn/studio) + Admin (/_lyn/admin)
lynrs serve --port 8080
```

## Full-Stack Showcase Apps

```bash
cargo run -- serve examples/site --port 8080       # Kumo Tea & Craft storefront
cargo run -- serve examples/taskboard --port 8080  # Rust TaskBoard (DnD, CSV Import, --split)
cargo run -- serve examples/roster --port 8080     # ShiftGrid Hospital Roster
cargo run -- serve examples/coop --port 8080       # BayaniCoop Member Portal
```

## Security & Hardening Baseline (H-01..H-35)

Lyn-Rust implements all 35 controls from the common Lyn hardening baseline (`feedback/hardening-baseline.md`), verified by `tests/hardening_baseline.rs` and `tests/e2e_server.rs`. Report security issues privately via [`SECURITY.md`](SECURITY.md).

Lyn-Rust is MIT licensed.
