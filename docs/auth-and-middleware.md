# Auth, Permissions and Middleware

Three things work together: your setup file says **who is asking**, attributes on functions say **who may**, and roles say **who has which permission**.

An app of `lynrs new` has the first of them, with `/register`, `/login` and `/dashboard` (not with `--minimal` or `--api`). This is what it takes in an app of your own:

```rust
// app/boot.rs
use std::sync::OnceLock;
use lyn::auth::AuthManager;
use lyn::Setup;

static AUTH: OnceLock<AuthManager> = OnceLock::new();

pub fn auth() -> &'static AuthManager {
    AUTH.get().expect("setup() makes it")
}

pub fn setup(s: &mut Setup) -> Result<(), String> {
    let db = s.open_db()?;
    let _ = AUTH.set(s.open_auth()?);          // users and sessions in the database; says who is asking

    s.permissions.attach_db(db.clone())?;
    if s.permissions.role_by_slug("editor").is_none() {
        let editor = s.permissions.create_role("Editor", "editor", "Writes the pages")?;
        s.permissions.set_role_permissions(editor.id, vec!["pages.*".into()])?;
        s.permissions.assign_role_to_user("1", editor.id)?;
    }
    Ok(())
}
```

```rust
// ui/pages/login.lynrs
use crate::bootstrap::auth;

pub fn sign_in(email: &str, password: &str, req: &Request) -> Result<(), RpcError> {
    auth().sign_in(req, email, password)?;
    Ok(())
}

pub fn sign_up(email: &str, name: &str, password: &str, req: &Request) -> Result<(), RpcError> {
    let user = auth().sign_up(email, name, password)?;
    auth().start_session(req, &user.id)?;
    Ok(())
}

pub fn sign_out(req: &Request) {
    auth().sign_out(req);
}

pub fn Login() -> Node {
    let mut email = state("");
    let mut password = state("");
    let mut error = state("");
    return (
        <form onSubmit={|e| {
            e.prevent_default();
            match sign_in(email, password) { Ok(_) => load_page("/editor"), Err(e) => error = e }
        }}>
            <input type="email" value={email} onInput={|e| email = e.target.value} />
            <input type="password" value={password} onInput={|e| password = e.target.value} />
            <button>Sign in</button>
            <button type="button" onClick={|| match sign_up(email, "Ann", password) { Ok(_) => load_page("/editor"), Err(e) => error = e }}>Sign up</button>
            <p class="error">{error}</p>
        </form>
    );
}

pub fn SignOut() -> Node {
    return (<button onClick={|| { sign_out(); load_page("/login"); }}>Sign out</button>);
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
            <SignOut />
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
| `#[rate_limit(max = 10, decay = 60)]` | At most 10 requests in 60 seconds from one [address](#rate-limits) |

They run before the function, wherever a request can reach it:

| On | Without the right | Without signing in |
| --- | --- | --- |
| A page | 403, a page that says `Forbidden` | The redirect, or else the app's page `/login`. Without either: 401, `Please sign in` |
| An endpoint | 403, `{"error":"Forbidden"}` | 401, `{"error":"Please sign in"}` |
| A server function | An error in the handler: `Forbidden` | `Please sign in` |
| A component | `#[permission]` only: it renders nothing, and its data isn't in the page | The same |

An attribute where it would guard nothing is a compile error, `LYNRS011`: `#[auth]` on a component that isn't a page, or on a function that only your own
server code calls. So is everything about an attribute that isn't written right: a misspelt name (`#[atuh]`), an option it doesn't have (`#[auth(role = "admin")]`), an empty key, a second
`#[auth]` on one function, `#![auth]`, a guard inside a function, or a comment such as `// lyn:auth` with a space. `lynrs check` names the line. A guard is for calls from outside: when one of your Rust functions calls `publish_page`, nothing is asked.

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

`s.open_auth()` settles it: the user whose session or token comes with the request. With users from elsewhere, say it yourself. `s.user(|req| ...)` gets each request and returns the id of the user, as text. It can read a session, a token, or anything you have; everything else in this guide only knows
that id. It is in `req.user_id` too, in pages, endpoints, server functions and live channels. **Without either, the app has one user**: whoever the [admin console](admin.md) lets in, who has every permission. While you develop, that is you, on this
computer, so nothing is closed to you. In production it is who has signed in to the console.

`#[auth("name")]` asks `s.ability`, and is closed when there is none:

```rust
// in setup()
s.ability(|req, name| name == "reports" && req.cookie("staff").is_some_and(|c| c == "a-signed-value"));
```

## Sign-in

```rust
// in setup()
let mut auth = s.open_auth()?;
auth.session_ttl_secs = 30 * 86400;        // 8 hours without it
```

`open_auth` keeps users in the table `users` and sessions in `_lyn_sessions`, so a restart signs nobody out. It signs with `APP_KEY`, and needs one of 32 bytes or more.

| | |
| --- | --- |
| `sign_up(email, name, password)` | A new user. A wrong address, one that is taken, or a password under 8 characters is an error that the visitor can read |
| `sign_in(req, email, password)` | Checks them and starts a session. The eleventh try in a minute for one account, from one visitor, is a 429 |
| `start_session(req, id)` | Signs in who you know from elsewhere: after `sign_up`, or [OAuth](#oauth) |
| `sign_out(req)` | Ends the session, on the server too |
| `set_password(id, new, Some(req))` | Ends all other sessions of that user. Check the old password first, with `attempt` |
| `end_sessions(id)` | Signs a user out everywhere |
| `user(req)`, `session(req)` | Who the request is from |
| `flash(req, key, text)`, `take_flash(req, key)` | A message for the next page |
| `attempt(email, password)` | Only checks them, without a limit of its own. Takes equally long for an unknown address |

`sign_in`, `start_session` and `sign_out` add the cookie to the answer, so they work in server functions and endpoints. **Go on with `load_page`**, not `navigate`: the layout is rendered again then, and shows the new user.

### A table of your own

```rust
// in setup()
use lyn::auth::{AuthManager, DatabaseUsers};

let db = lyn::db::Connection::open_memory()?; // the app's database
db.exec("CREATE TABLE members (id INTEGER PRIMARY KEY, email TEXT NOT NULL, name TEXT, password_hash TEXT, shop TEXT)")?;
let secret = s.env.app_key().unwrap_or_default();
if s.production {
    let auth = AuthManager::with_database(&secret, s.production, &db)?.with_users(DatabaseUsers::table(&db, "members")?);
    let a = auth.clone();
    s.user(move |req| a.user(req).map(|u| u.id));
}
```

It needs the columns `id`, `email`, `name` and `password_hash`; others are yours. For users that are somewhere else, write an `impl UserStore`, and an `impl SessionStore` for sessions. Give a `UserStore` with more than a thousand users its own `with_role`: without it, the Admin Console's sign-in with one click looks for administrators among the first thousand only.
`AuthManager::new(secret, production)?` keeps both in memory, for tests: `create_user_with_password(id, email, name, password, roles)` adds its users.

Passwords are hashed with PBKDF2-HMAC-SHA256 in 600,000 rounds. That takes about half a second, and with `lynrs serve` a little more. For tests,
`auth.password_rounds = 10_000;` makes it fast. When someone signs in whose hash has fewer rounds than that setting, they get a new one.

### Acting as another user

`auth().impersonate(req, "2")?` makes the session of this request act as user 2, and `auth().stop_impersonating(req)` goes back. Check first who may do that.

While you develop, [Studio](studio.md#acting-as-another-account) does it with a click, for your browser alone.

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

`auth().user(req)` accepts the token as it does a session. Tokens are signed with `APP_KEY`; a new secret ends them all. `auth().revocations.revoke(&id)` ends one, by the
id that `issue_token` gives. With `open_auth`, the list of ended tokens is in the database.

Clocks of two computers differ a little, so a token counts for 30 seconds more than it says. `auth.token_leeway_secs` in the setup file changes that.

## Permissions

`#[permission]` and `permission="..."` in [markup](components.md#permissions-in-markup) define the permissions by using them. Without a `label` and a `group`, the console calls `orders.refund` "Orders — Refund" and
lists it under "Orders". Roles hold permissions, and users have roles, directly or through a group:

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

In a component, `is_allowed("pages.edit")` asks for the visitor; it works in event handlers too. In an endpoint or a server function it is always `false`: use the attribute there. When a
component's browser code asks, the visitor's permissions are in the page's source (`<meta name="lyn-permissions">`). A page that doesn't ask has no such list, and the roles aren't looked up for it.

## Rate limits

`#[rate_limit(max = 10, decay = 60)]` counts requests for this function by the visitor's address, before anything else is asked. Too many give a 429, `Too Many Requests`, with
`Retry-After`. Functions with the same `key = "search"` count together. Counters are in memory.
One connection usually has a whole network of IPv6 addresses, so those with the same first half (a `/64`) count as one.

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

```rust
// in setup()
s.middleware("office-hours", |req, next| {
    let hour = lyn::schedule::unix_to_cron_time(lyn::http::middleware::now_unix()).hour;
    if hour < 8 { return Response::text(403, "We open at eight"); }
    next(req)
});
s.middleware_everywhere(|req, next| {
    let start = std::time::Instant::now();
    let res = next(req);
    println!("{:?} {} {} in {} ms", req.user_id, req.path, res.status, start.elapsed().as_millis());
    res
});
```

```rust
// ui/pages/orders.lynrs
#[auth]
#[middleware("office-hours")]
pub fn cancel_order(id: i64) -> Result<String, String> {
    Ok(format!("Order {id} is cancelled"))
}

#[middleware("office-hours")]
pub fn Orders() -> Node {
    let mut said = state("");
    return (<button onClick={|| said = match cancel_order(7) { Ok(t) => t, Err(e) => e }}>Cancel {said}</button>);
}
```

`#[middleware("a", "b")]` names them in the order in which they run. They come after the other guards of the function, so `req.user_id` is the visitor. `next(req)` goes on; without it, your response is the answer.

| | Around | Knows the user |
| --- | --- | --- |
| `s.middleware(name, f)` | The pages, endpoints and server functions with `#[middleware(name)]`, and the channels of [`live()`](live.md) that load with them | Yes |
| `s.middleware_everywhere(f)` | All pages, endpoints and server functions of `.lynrs` files | Yes |
| `s.app.pipeline.push(name, Arc::new(f))` | Every request, also for files and live updates. Studio, the admin console, `/_lyn/health` and the browser scripts answer before them | No: it can say who that is, with `req.user_id = Some(...)` |

- A name that the setup doesn't have keeps the app from starting.
- For a server function, the text of a refusal is the error that the handler gets. Headers that a middleware adds count for pages and endpoints only.
- One that panics refuses the request.

`s.app.get("/ping", |_| Response::text(200, "pong"))` and `s.app.post(...)` add routes by hand. Only the pipeline is around these.

## OAuth

The setup file from [the start](#auth-permissions-and-middleware), with a sign-in through GitHub:

```rust
// app/boot.rs
use std::sync::OnceLock;
use lyn::auth::{AuthManager, OAuthClient, OAuthProviderConfig};
use lyn::db::Connection;
use lyn::Setup;

static AUTH: OnceLock<AuthManager> = OnceLock::new();
static DB: OnceLock<Connection> = OnceLock::new();
static GITHUB: OnceLock<(OAuthClient, OAuthProviderConfig)> = OnceLock::new();

pub fn auth() -> &'static AuthManager {
    AUTH.get().expect("setup() makes it")
}
pub fn db() -> &'static Connection {
    DB.get().expect("setup() opens it")
}
pub fn github() -> &'static (OAuthClient, OAuthProviderConfig) {
    GITHUB.get().expect("setup() makes it")
}

pub fn setup(s: &mut Setup) -> Result<(), String> {
    let db = s.open_db()?;
    db.exec("CREATE TABLE IF NOT EXISTS logins (provider TEXT, their_id TEXT, user_id TEXT NOT NULL, PRIMARY KEY (provider, their_id))")?;
    let client = OAuthClient::new(&s.env.app_key().unwrap_or_default(), s.production)?;
    let provider = OAuthProviderConfig::github(&s.env.get_or("GITHUB_ID", ""), &s.env.get_or("GITHUB_SECRET", ""), "https://shop.example.com/login/github/back");
    let _ = GITHUB.set((client, provider));
    let _ = AUTH.set(s.open_auth()?);
    let _ = DB.set(db);
    Ok(())
}
```

```rust
// ui/api/github.lynrs
use crate::bootstrap::{auth, db, github};

#[route("GET", "/login/github")]
pub fn to_github() -> Result<Response, RpcError> {
    let (client, provider) = github();
    Ok(client.redirect_response(provider)?)
}

#[route("GET", "/login/github/back")]
pub fn from_github(req: &Request) -> Result<Response, RpcError> {
    let (client, provider) = github();
    let them = client.callback(provider, req).map_err(|_| RpcError::unauthorized("GitHub didn't sign you in"))?;
    let known = db().query_one("SELECT user_id FROM logins WHERE provider = ? AND their_id = ?", &[(&them.provider).into(), (&them.id).into()])?;
    let Some(row) = known else {
        return Ok(Response::redirect("/login?unknown=1", 303)?);       // or make an account here
    };
    auth().start_session(req, row["user_id"].as_str().unwrap_or(""))?;
    Ok(Response::redirect("/", 303)?)
}
```

There are `github`, `google`, `discord` and `microsoft`; for others, fill in an `OAuthProviderConfig` with their `https://` addresses. `callback` checks the signed `state`, uses PKCE, and gives an `OAuthUser`.

**Know people by `provider` and `id`**, not by their address: `them.email` is there only when the provider says that it is confirmed, and even then it can move to somebody else.

## Common mistakes

| What you see | Cause |
| --- | --- |
| Everything is allowed while developing | There is no `s.open_auth()` or `s.user`, so you are the admin. Add one |
| `Weak secret: expected at least 32 bytes, got 0` at the start | `APP_KEY` is missing |
| Signing in works, and the next page says `Please sign in` | In production the cookie is `Secure`: use HTTPS. Or the app was restarted in between |
| Signed out after each change while developing | `lynrs serve` restarts the app, and the sessions of `AuthManager::new` are in memory. Use `s.open_auth()` |
| The header still shows `Sign in` after signing in | `navigate` keeps the layout. Use `load_page` |
| `... has #[middleware("x")], and the setup has no s.middleware("x", ...)` | The names differ, or `"bootstrap"` isn't set in `lyn.json` |
| `no browser calls helper(), so #[permission] guards nothing` | The attribute is on a function that only your Rust calls. Put it on the one that handlers call |
| `There is a role "author" already` at the start | The role is in the database already: see [Permissions](#permissions) |
