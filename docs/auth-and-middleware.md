# Auth, Permissions and Middleware

Three things work together: your setup file says **who is asking**, attributes on functions say **who may**, and roles say **who has which permission**.

```rust
// setup.rs
use std::sync::OnceLock;
use lyn::auth::AuthManager;
use lyn::Setup;

static AUTH: OnceLock<AuthManager> = OnceLock::new();

pub fn auth() -> &'static AuthManager {
    AUTH.get().expect("setup() makes it")
}

pub fn setup(s: &mut Setup) -> Result<(), String> {
    let users = AuthManager::new(&s.env.get_or("APP_SECRET", ""), s.production)?;
    users.create_user_with_password("1", "ann@example.com", "Ann", "correct horse", vec![])?;
    users.create_user_with_password("2", "bob@example.com", "Bob", "battery staple", vec![])?;
    let _ = AUTH.set(users);

    // Who is asking: the id of the user, or None
    s.user(|req| auth().user(req).map(|u| u.id));

    let editor = s.permissions.create_role("Editor", "editor", "Writes the pages")?;
    s.permissions.set_role_permissions(editor.id, vec!["pages.*".into()])?;
    s.permissions.assign_role_to_user("1", editor.id)?;
    Ok(())
}
```

```rust
// ui/pages/login.lynrs
use crate::bootstrap::auth;

pub fn Login() -> Node {
    return (
        <form method="post" action="/login">
            <input name="email" type="email" required />
            <input name="password" type="password" required />
            <button>Sign in</button>
            <p class="error">{if Page::query("failed", "") != "" { "Wrong address or password" } else { "" }}</p>
        </form>
    );
}

#[route("POST", "/login")]
#[rate_limit(max = 10, decay = 60)]
pub fn sign_in(email: String, password: String, req: &Request) -> Result<Response, String> {
    let Some(user) = auth().attempt(&email, &password) else {
        return Response::redirect("/login?failed=1", 303);
    };
    let mut res = Response::redirect("/editor", 303)?;
    auth().login(&user.id, req.is_https, &mut res)?;
    Ok(res)
}

#[route("POST", "/logout")]
pub fn sign_out(req: &Request) -> Result<Response, String> {
    let mut res = Response::redirect("/login", 303)?;
    auth().logout(req, &mut res);
    Ok(res)
}
```

```rust
// ui/pages/editor.lynrs
use crate::bootstrap::auth;

#[permission("pages.publish", label = "Publish pages", group = "Pages")]
pub fn publish_page(id: i64) -> Result<String, String> {
    Ok(format!("Page {id} is online"))
}

#[route("GET", "/editor")]
#[auth(redirect = "/login")]
pub fn Editor(req: &Request) -> Node {
    let name = auth().user(req).map(|u| u.name).unwrap_or_default();
    return (
        <main>
            <p>Signed in as {name}</p>
            <PublishButton />
            <form method="post" action="/logout"><button>Sign out</button></form>
        </main>
    );
}

#[permission("pages.publish")]
pub fn PublishButton() -> Node {
    let mut message = state("");
    return (
        <p>
            <button onClick={|| message = match publish_page(7) { Ok(m) => m, Err(e) => e }}>Publish</button>
            {message}
        </p>
    );
}
```

Give a server function with a guard a `Result`, as `publish_page` has: only then can the handler show `Forbidden` or `Please sign in`.

## Protecting functions, endpoints and pages

| Attribute | Asks |
| --- | --- |
| `#[auth]` | That someone is signed in |
| `#[auth("reports")]` | `s.ability(...)`, whether this user has the ability |
| `#[auth(redirect = "/login")]` | As `#[auth]`; a page then sends visitors who aren't signed in there. With an ability: `#[auth("reports", redirect = "/login")]` |
| `#[permission("pages.publish")]` | That a role of the user has the permission. Several: all of them. `"a\|b"`: one of them |
| `#[rate_limit(max = 10, decay = 60)]` | At most 10 requests in 60 seconds from one address |

They run before the function, wherever a request can reach it:

| On | Without the right | Without signing in |
| --- | --- | --- |
| A page | 403, a page that says `Forbidden` | 401, `Please sign in`, or the redirect |
| An endpoint | 403, `{"error":"Forbidden"}` | 401, `{"error":"Please sign in"}` |
| A server function | An error in the handler: `Forbidden` | `Please sign in` |
| A component | `#[permission]` only: it renders nothing, and its data isn't in the page | The same |

An attribute where it would guard nothing is a compile error, `LYNRS011`: `#[auth]` on a component that isn't a page, or on a function that only your own
server code calls. A guard is for calls from outside: when one of your Rust functions calls `publish_page`, nothing is asked.

**A function without an attribute is open to everyone.** Each server function that a handler calls is an address of its own, also when the only page that calls
it is protected. Put the guard on the function.

A guard knows who, not which. Check that the record belongs to the user in the function itself, which can take the request:

```rust
// ui/api/notes.lynrs
#[route("GET", "/api/notes/{id}")]
#[auth]
pub fn note(id: i64, req: &Request) -> Result<String, RpcError> {
    let (owner, text) = ("1", "Buy tea"); // from the database, by id
    if req.user_id.as_deref() != Some(owner) { return Err(RpcError::not_found(format!("No note {id}"))); }
    Ok(text.to_string())
}
```

## Who is asking

`s.user(|req| ...)` gets each request and returns the id of the user, as text. It can read a session, a token, or anything you have; everything else in this guide only knows
that id. It is in `req.user_id` too, in pages, endpoints, server functions and live channels. **Without `s.user`, the app has one user**: whoever the [admin console](admin.md) lets in, who has every permission. While you develop, that is you, on this
computer, so nothing is closed to you. In production it is who has signed in to the console.

`#[auth("name")]` asks `s.ability`, and is closed when there is none:

```rust
// in setup()
s.ability(|req, name| name == "reports" && req.cookie("staff").is_some_and(|c| c == "a-signed-value"));
```

## Sign-in

`AuthManager` checks passwords and keeps sessions.

| | |
| --- | --- |
| `create_user_with_password(id, email, name, password, roles)` | Adds a user, with a hash of the password |
| `add_user(AuthUser { ... })` | Adds one with a hash you have |
| `attempt(email, password)` | `Some(user)` when they fit. Takes equally long for an unknown address |
| `login(id, is_https, &mut res)` | Starts a session and puts its cookie in the response. `true` makes the cookie `Secure`; in production it always is |
| `logout(req, &mut res)` | Ends the session on the server too |
| `user(req)`, `session(req)` | Who the request is from |
| `regenerate_session(sid, is_https, &mut res)` | A new session id, for after a change of rights |
| `session_ttl_secs` | 8 hours, unless you change the field before you share the manager |

**Users and sessions are in memory.** A restart signs everyone out, and users come from your database into the manager at the start:

```rust
// in setup()
use lyn::auth::AuthUser;
use lyn::crypto::{hash_password_default, verify_password};

let db = lyn::db::Connection::open_memory()?;
db.exec("CREATE TABLE users (id INTEGER PRIMARY KEY, email TEXT UNIQUE, name TEXT, password_hash TEXT)")?;
let hash = hash_password_default("correct horse").map_err(|e| e.to_string())?;
db.execute("INSERT INTO users (email, name, password_hash) VALUES (?, ?, ?)", &["ann@example.com".into(), "Ann".into(), hash.clone().into()])?;
assert!(verify_password("correct horse", &hash));

for r in db.query("SELECT * FROM users", &[])? {
    let text = |k: &str| r[k].as_str().unwrap_or("").to_string();
    auth().add_user(AuthUser {
        id: r["id"].as_i64().unwrap_or(0).to_string(),
        email: text("email"),
        name: text("name"),
        password_hash: text("password_hash"),
        roles: vec![],
    });
}
```

Call `add_user` as well when someone signs up, changes a name or a password.

Sign in with a form and an endpoint, as above, rather than with a server function: a server function has no response to put the session cookie in. The page that follows is
loaded in full, so the layout shows the new user.

Passwords are hashed with PBKDF2-HMAC-SHA256 in 600,000 rounds. In an optimized build that takes about half a second; in a development build, with `lynrs serve`, about four seconds, so
signing in and making users is slow there. `users.password_rounds = 10_000;` makes creating test users fast, but not the first sign-in of each: it makes a new hash with
all rounds.

### Acting as another user

`auth().impersonate(req, "2")?` makes the session of this request act as user 2, and `auth().stop_impersonating(req)` goes back. Check first who may do that.

## Tokens

For programs that use your endpoints:

```rust
// ui/api/tokens.lynrs
use crate::bootstrap::auth;

#[route("POST", "/api/token")]
#[rate_limit(max = 5, decay = 60)]
pub fn token(email: String, password: String) -> Result<Json, RpcError> {
    let user = auth().attempt(&email, &password).ok_or_else(|| RpcError::unauthorized("Wrong address or password"))?;
    let (token, _id) = auth().issue_token(&user.id, 30 * 86400).map_err(RpcError::internal)?;
    Ok(Json::from_pairs([("token", Json::from(token))]))
}
```

```bash
curl -H "Authorization: Bearer $TOKEN" http://127.0.0.1:8080/api/notes/1
```

`auth().user(req)` accepts the token as it does a session. Tokens are signed with `APP_SECRET`; a new secret ends them all. `auth().revocations.revoke(&id)` ends one, by the
id that `issue_token` gives. The list of ended tokens is in memory, or in a file with
`users.revocations = TokenRevocations::file("storage/revoked")?` in the setup file: without that, a restart makes them valid again.

## Permissions

`#[permission]` and `permission="..."` in [markup](components.md#permissions-in-markup) define the permissions by using them. Roles hold permissions, and users have roles,
directly or through a group:

| On `s.permissions` | |
| --- | --- |
| `create_role(name, slug, description)` | Gives the role, with its `id` |
| `set_role_permissions(role, vec![...])` | Keys like `pages.publish`; `pages.*` for all that start so; `*` for all |
| `assign_role_to_user(user, role)` | |
| `create_user_group(name, slug, description)`, `add_user_to_group(group, user)`, `assign_role_to_group(group, role)` | |
| `define(key, label, group, description, "")` | A permission that only your code asks for |
| `check(Some("1"), "pages.publish")` | Asks |
| `attach_db(db)` | Keeps roles and groups in the database |

With `attach_db`, they are in seven tables that start with `lyn_`, and can be edited in the admin console, under [Access Control](admin.md#access-control). Creating a role that is there
already is an error then, so do it once:

```rust
// in setup()
let db = lyn::db::Connection::open_memory()?; // the app's database
s.permissions.attach_db(db.clone())?;
if db.scalar_int("SELECT COUNT(*) FROM lyn_roles WHERE slug = 'author'", &[])? == 0 {
    let author = s.permissions.create_role("Author", "author", "")?;
    s.permissions.set_role_permissions(author.id, vec!["pages.edit".into()])?;
}
```

In a component, `is_allowed("pages.edit")` asks for the visitor; it works in event handlers too. In an endpoint or a server function it is always `false`: use the attribute there. The
visitor's permissions are in the page's source.

## Rate limits

`#[rate_limit(max = 10, decay = 60)]` counts requests for this function by the visitor's address, before anything else is asked. Too many give a 429, `Too Many Requests`, with
`Retry-After`. Functions with the same `key = "search"` count together. Counters are in memory.

Behind a proxy, name it in [`LYN_TRUSTED_PROXIES`](building-and-deploying.md#https-and-the-proxy), or all visitors count as one.

To count by something else, such as the user or an email address, do it in the function (`by = "email"` is an error):

```rust
// ui/api/reset.lynrs
use std::sync::LazyLock;
use lyn::http::RateLimiter;

static LIMIT: LazyLock<RateLimiter> = LazyLock::new(RateLimiter::new);

#[route("POST", "/api/reset")]
pub fn ask_reset(email: String) -> Result<&'static str, RpcError> {
    let r = LIMIT.check(&email.to_lowercase(), 3, 3600);
    if !r.allowed { return Err(RpcError::new(429, format!("Try again in {} seconds", r.retry_after))); }
    Ok("Look in your mail")
}
```

## Cookies

```rust
// ui/api/theme.lynrs
use lyn::http::CookieOptions;

#[route("POST", "/theme")]
pub fn set_theme(name: String, req: &Request) -> Result<Response, String> {
    let mut res = Response::redirect(req.query_param("from").unwrap_or("/"), 303)?;
    res.set_cookie("theme", &name, &CookieOptions { max_age: Some(365 * 86400), secure: true, ..CookieOptions::default() })?;
    Ok(res)
}
```

The defaults are `Path=/`, `HttpOnly` and `SameSite=Lax`, for as long as the browser is open, and not `Secure`.

A server function adds a cookie to its answer with `lyn::http::set_rpc_cookie(name, value, Some(seconds))`, and removes it with `clear_rpc_cookie(name)`. They are `Secure` over
HTTPS, and always in production.

## Middleware

Code around every request goes in the setup file:

```rust
// in setup()
use std::sync::Arc;
use std::time::Instant;

s.app.pipeline.push("log", Arc::new(|req, next| {
    let start = Instant::now();
    let res = next(req);
    println!("{} {} {} in {} ms", req.method, req.path, res.status, start.elapsed().as_millis());
    res
}));

s.app.pipeline.push("maintenance", Arc::new(|req, next| {
    if std::path::Path::new("maintenance").exists() {
        return Response::text(503, "Back in a minute");
    }
    next(req)
}));
```

- They run in the order in which you add them, around pages, endpoints, server functions, static files and live updates. Studio, the admin console,
  `/_lyn/health` and the browser scripts answer before them.
- `next(req)` goes on. Without it, your response is the answer.
- A middleware can change the request. `req.user_id = Some(...)` says who is asking; `s.user` isn't called then.
- `#[middleware("...")]` on a function is an error (`LYNRS011`): there is no middleware for single routes. Look at `req.path`, or call a function at the start of yours.

`s.app.get("/ping", |_| Response::text(200, "pong"))` and `s.app.post(...)` add routes by hand.

## OAuth

`lyn::auth::OAuthClient` has the parts of a sign-in with GitHub, Google, Discord or Microsoft (PKCE, a signed `state`, only confirmed email addresses), but it **can't reach these
services in this version**: they need HTTPS, which the [client](endpoints.md#calling-other-services) doesn't speak. With a provider of your own on plain `http://`, or a proxy, set the addresses in
`OAuthProviderConfig`.

## Common mistakes

| What you see | Cause |
| --- | --- |
| Everything is allowed while developing | There is no `s.user`, so you are the admin. Add it |
| `Weak secret: expected at least 32 bytes, got 0` at the start | `APP_SECRET` is missing |
| Signing in works, and the next page says `Please sign in` | In production the cookie is `Secure`: use HTTPS. Or the app was restarted in between |
| Signed out after each change while developing | `lynrs serve` restarts the app, and sessions are in memory |
| `no browser calls helper(), so #[permission] guards nothing` | The attribute is on a function that only your Rust calls. Put it on the one that handlers call |
| `UNIQUE constraint failed: lyn_roles.slug` at the start | The role is in the database already: see [Permissions](#permissions) |
