# Admin Console

The Admin Console is a place for an app's own admin functions at `/_lyn/admin`: lists, forms, CSV imports and actions, taken from functions you mark with `#[admin]`, and the management of roles and
**Permission Objects**. Its page is the same in every Lyn port. Its **Docs** tab says about each part what this page says, with the numbers of your app.

## Admin functions

```rust
// ui/admin/orders.lynrs
use std::sync::Mutex;

#[derive(Clone)]
pub struct AdminOrder {
    pub id: i64,
    pub item: String,
    pub cents: i64,
}

static ORDERS: Mutex<Vec<AdminOrder>> = Mutex::new(Vec::new()); // your database

/// All orders, the newest first.
#[admin(group = "Orders", kind = "table", title = "All orders", columns = "id, item, cents", order = 1)]
pub fn admin_orders() -> Vec<AdminOrder> {
    ORDERS.lock().unwrap().iter().rev().cloned().collect()
}

#[admin(group = "Orders", kind = "import", title = "Import orders")]
pub fn import_orders(csv: String) -> Result<String, String> {
    let rows = lyn::admin::parse_csv_rfc4180(&csv);
    let mut orders = ORDERS.lock().unwrap();
    for (i, row) in rows.iter().enumerate().skip(1) {
        let [item, cents] = row.as_slice() else { return Err(format!("Line {} needs two columns", i + 1)); };
        let cents = cents.trim().parse().map_err(|_| format!("Line {}: {cents} is no number", i + 1))?;
        let id = orders.len() as i64 + 1;
        orders.push(AdminOrder { id, item: item.clone(), cents });
    }
    Ok(format!("{} orders imported", rows.len().saturating_sub(1)))
}

#[admin(group = "Orders", kind = "action", title = "Delete an order", confirm = "Delete it for good?", danger = true)]
pub fn delete_order(id: i64) -> Result<String, String> {
    let mut orders = ORDERS.lock().unwrap();
    let before = orders.len();
    orders.retain(|o| o.id != id);
    if orders.len() == before { Err(format!("There is no order {id}")) } else { Ok(format!("Order {id} is gone")) }
}
```

An admin function is a Rust function with parameters and a result that [JSON can hold](components.md#state). Markup isn't possible (`LYNRS011`). For the console, `#[admin]` takes:

| Option | Default | Meaning |
| --- | --- | --- |
| `group` | `General` | The tab it is in |
| `kind` | `table` | How the result is shown: see below |
| `title` | the function's name | |
| `description`, `icon` | none, by its kind | |
| `order` | 100 | Lower comes first |
| `group_order` | none | Where its tab stands among the others |
| `columns` | all | Of a table, separated by commas |
| `confirm` | none | A question before it runs |
| `danger` | `false` | Shown in red |
| `submit_label` | by its kind | The text on the button |
| `auto_load` | `true` | Load when its tab opens |
| `hidden` | `false` | Not in the Console. For a function with a `#[route]`, which then answers only who the Console lets in |
| `ability` | none | Who sees and runs it: [see below](#who-may-use-it) |

| `kind` | Result |
| --- | --- |
| `table`, `log` | A list of structs. The console searches, sorts and turns pages in the browser, and saves them as CSV |
| `stats` | A struct: each field is a card, and a field with a list of structs a table |
| `chart` | A list of structs with a `label` and a `value` |
| `detail` | A struct |
| `form`, `action` | A message, or a struct |
| `import` | A message, or a struct of numbers. See [Imports](#imports) |
| `custom` | Anything |

The first line of the function's `///` comment is the description, when there is none.

A `table`, `log`, `stats`, `chart` or `detail` is loaded when its tab opens, unless it must be told something first. The other kinds always wait for their button, and the tables beside them are loaded again
afterwards.

### Fields

Parameters become fields. Numbers, a checkbox for `bool`, a choice for an enum, and JSON for lists and structs. The name of a `String` decides its field: `email`, `due_date`, `site_url`, `password`, and several lines
for `note`, `message`, `description` and the like. `Option` may stay empty. `req: &Request` is no field: `req.user_id` says who runs the function.

`#[field]` says it another way, once for each parameter:

```rust
// ui/admin/deliveries.lynrs
#[admin(group = "Orders", kind = "form", title = "Send a parcel", submit_label = "Send", order = 5)]
#[field("carrier", options = "post: The post, bike: A bicycle", help = "How it goes")]
#[field("pieces", label = "Parcels", min = 1, max = 20, default = 1)]
#[field("note", input = "textarea", rows = 3, placeholder = "Leave it at the door", required = false)]
pub fn send_parcel(order: i64, carrier: String, pieces: i64, note: Option<String>) -> Result<String, String> {
    if !["post", "bike"].contains(&carrier.as_str()) { return Err("Choose how it goes".into()); }
    Ok(format!("{pieces} for order {order} by {carrier}. {}", note.unwrap_or_default()))
}
```

It takes `label`, `input` (`text`, `textarea`, `number`, `checkbox`, `select`, `date`, `email`, `password`, `json` and the other kinds of `<input>`), `options`, `placeholder`, `help`, `default`, `required`, `min`, `max`,
`step` and `rows`. It changes the form only: a function checks what it gets, as anybody may send something else.

### Without `#[admin]`

These are in the Console too, by their name: endpoints at `/admin` or `/api/admin` and below, functions called `admin_...`, those of a file in a folder `admin`, and those with an `#[auth("...")]` whose ability has `admin`
in it. What they are (a table, a form, a question before a deletion) follows from their name, method and parameters. Plain functions that no page calls and that have no `#[route]` aren't guessed.

Such an endpoint has only its own guard at its own address: **being in the Console doesn't protect it**. Give it `#[admin(...)]`, `#[auth]` or `#[permission]`. `#[admin(hidden = true)]` keeps one out, and
`s.admin.auto_discover(false)` in the setup file all of them.

### From the setup file

```rust
// in setup()
use lyn::admin::{AdminGroupMeta, AdminItem};

s.admin.register_group(AdminGroupMeta { name: "Tools".into(), icon: "settings".into(), order: 90, description: "For the shop's own people".into() });
s.admin.register(AdminItem {
    title: "Say hello".into(),
    group: "Tools".into(),
    ..AdminItem::new("hello", "action", |req, _args| Ok(format!("Hello, {}", req.user_id.as_deref().unwrap_or("you")).into()))
});
```

`s.admin.set_params("hello", vec![...])` gives it fields.

### Imports

The console reads a CSV file, or pasted text, and shows its first rows before it is sent. The function gets either the text in `csv: String`, as above, or the rows, by the names in the first line:

```rust
// ui/admin/teas.lynrs
use std::collections::HashMap;

#[admin(group = "Teas", kind = "import", title = "Import teas", columns = "name, cents")]
pub fn import_teas(rows: Vec<HashMap<String, String>>, dry_run: bool) -> Result<String, String> {
    for (i, row) in rows.iter().enumerate() {
        let cents: i64 = row.get("cents").and_then(|c| c.parse().ok()).ok_or(format!("Line {}: cents is no number", i + 2))?;
        if !dry_run { println!("{} for {cents}", row["name"]); }
    }
    Ok(format!("{} teas", rows.len()))
}
```

`columns` makes a template to download. `lyn::admin::parse_csv_rfc4180` reads the text of a CSV file, with quotes and line breaks in fields; its result starts with the first line.

## Who may use it

**A function with `#[admin]` is only for who the Console lets in**: through the Console, or at a `#[route]` of its own. Others get a 401, `Only for the Admin Console`. Event handlers can't call it
(`LYNRS011`).

With `#[permission]` or `#[auth]` beside it, the user is asked for that as well. `req.user_id` has the user's id.

```rust
// ui/admin/refunds.lynrs
#[admin(group = "Orders", kind = "form", title = "Refund")]
#[permission("orders.refund", label = "Refund orders", group = "Orders")]
pub fn refund(id: i64, cents: i64) -> Result<String, String> {
    Ok(format!("{cents} cents back for order {id}"))
}
```

`ability = "orders.refund"` shows the item only to who has this [permission](auth-and-middleware.md#permissions), or the ability that `s.ability` gives. Others who send it get a 403.

### Signing in

| What the app has | Who comes in |
| --- | --- |
| Nothing of the below, in development | This computer, and no other |
| Nothing of the below, in production | Nobody: `Lyn Admin is disabled in production until a guard, ability, or LYN_ADMIN_PASSWORD is configured` |
| `s.open_auth()` | Its accounts with a role `admin`, `super`, `superadmin`, `super_admin` or `owner`, or with the permission `*`. They sign in at `/_lyn/admin/login` with name or email and password |
| `s.admin_ability("console.open")` | Users with this permission or ability: signed in to the app, or at the Console's sign-in page |
| `s.admins(\|req\| ...)` | Those that your rule about the request answers `true` for. Others get a 403 |
| `s.admin_login(\|name, password\| ...)` | Those for whom it answers with the id of a user |
| `LYN_ADMIN_PASSWORD` or `LYN_ADMIN_PASSWORD_HASH` in the environment or `.env` | One name and password for all. The name is `LYN_ADMIN_EMAIL` or `LYN_ADMIN_USER`, or else `admin` |

They work together: whoever one of them lets in is in.

While the accounts can't be read, because the database is gone or damaged, the Console is closed to whoever needs one, you too: its pages answer 403 and its API 503, with that reason, and the terminal says what the database said. `s.admins(...)`, `s.admin_login(...)` and `LYN_ADMIN_PASSWORD` need no account and go on working, unless your rule reads the database itself. A rule that panics lets nobody in.

```rust
// in setup()
s.user(|req| req.cookie("who").map(str::to_string));    // your own check

s.admin_ability("console.open");                        // users with this permission, or this ability
s.admins(|req| req.cookie("who") == Some("boss"));      // any rule about the request
s.admin_login(|name, password| {                        // the Console's sign-in page: the id of the user, or None
    (name == "ann" && password == "correct horse").then(|| "1".to_string())
});
```

With `admin_login` and with an account, the Console's functions and endpoints run for that user, or for the one who is signed in to the app in the same browser. Signing in to the
Console signs nobody in to the app; signing out ends both.

In development, the sign-in page lists up to 50 administrators' accounts of `s.open_auth()`, for signing in with one click and without a password. Production has no such list, and refuses the call behind it. As it asks for no password, it is only for you, at this computer:

- The address in the browser has to be `localhost`, `*.localhost`, `127.0.0.1` or `[::1]`. A name in `LYN_ADMIN_HOSTS` doesn't count, since it may be a tunnel's: the sign-in page then says to open it at `localhost`.
- It is off once `LYN_ADMIN_PASSWORD` (or its hash), `s.admin_ability(...)`, `s.admin_login(...)` or `s.admins(...)` says who may come in: sign in with that instead. Whoever came in with a click before is asked too.
- A visitor of a tunnel or a proxy doesn't get it, though those connect from `127.0.0.1` too: a request whose headers name another address (`X-Forwarded-For`, `X-Real-IP`, `CF-Connecting-IP`, `Forwarded` and others like them) or another host (`X-Forwarded-Host`) isn't this computer's. Without a password or a rule of the app, the same goes for the whole Console.

To show the Console to somebody through a tunnel, set `LYN_ADMIN_PASSWORD`, and put the tunnel's name in `LYN_ADMIN_HOSTS`.

**What passes on no address opens the Console to everyone it lets in**, because nothing tells its visitors from you. Never put these in front of a development server that others can reach:

- Raw TCP forwards: `ssh -R`, `ngrok tcp`, a port forwarded in a router.
- A proxy that isn't set to pass the address on. nginx's plain `proxy_pass` is one.

A proxy needs these lines in nginx. Apache passes the address on by itself; add `ProxyPreserveHost On`.

```nginx
proxy_set_header Host $host;
proxy_set_header X-Forwarded-For $proxy_add_x_forwarded_for;
```

With them, you can open the Console and [Studio](studio.md#who-can-open-it) through a proxy on your own computer, and others can't.

A session lasts eight hours. It is in the app's database when `s.open_db()` opened one, and otherwise ends when the app restarts. It also ends when the password or the account's role changes. Who no longer has the ability of `s.admin_ability(...)` is told `Access Denied`, and is let in again when they have it. After ten attempts in a minute
from one address, or twenty in five minutes for one account from addresses that never signed in to it, the next get a 429.

`LYN_ADMIN_HOSTS=admin.example.com` in `.env` names the hosts that the Console answers to, separated by commas. In development it answers to `localhost` and IP addresses, and to these, also with a password: another site could give its own name this computer's address.

A hash keeps the password itself out of your files. Make one with Python, and put it in single quotes in `.env`:

```bash
python3 - <<'PY'
import base64, getpass, hashlib, os
salt = os.urandom(16)
key = hashlib.pbkdf2_hmac("sha256", getpass.getpass().encode(), salt, 600000)
text = lambda b: base64.urlsafe_b64encode(b).decode().rstrip("=")
print(f"LYN_ADMIN_PASSWORD_HASH='$pbkdf2-sha256$600000${text(salt)}${text(key)}'")
PY
```

Checking a hash takes about half a second in an optimized app and four in a development build.

## Access Control

Roles, groups and Permission Objects decide what `#[permission("...")]`, `permission="..."` and `is_allowed("...")` answer: see [Permissions](auth-and-middleware.md#permissions).

- A **Permission Object** is a permission that your code names: in `#[permission("orders.refund")]`, `permission="orders.refund"` and `is_allowed("orders.refund")`. The app collects them, with the places that ask for
  each. `label`, `group` and `description` in `#[permission]` say what it is; without them, the label is made of the key (`Refund`), and the group of its first part (`Orders`). A key that no code names is made
  in the Console, or with `s.permissions.define(...)`.
- A **role** has a list of permission keys. `orders.*` covers all that start with `orders.`, and `*` all. An app without users has a role `Administrator`, with `*`, for whoever the Console lets in.
- A **user group** has users and roles. Users are the ids that `s.user` or `s.open_auth()` gives, as text.
- The **inspector** shows what a user may do, and which role or group gives it.

Who may open it: administrators (as [above](#signing-in), or with the ability `admin`), whoever signed in with `LYN_ADMIN_PASSWORD`, and users with the permission `admin.rbac`, who can hand out only what they hold
themselves. Being let in to the Console by `s.admin_ability(...)` alone isn't enough: whoever could change roles could give themselves everything.

Changes need the permissions [in the database](auth-and-middleware.md#permissions): `let db = s.open_db()?; s.permissions.attach_db(db)?;` in the setup file. Without it, the roles that your code makes are shown, and the page offers no changes.

The accounts are those of `s.open_auth()`, or of a table `users`. List others in the setup file:

```rust
// in setup()
use lyn::admin::ConsoleUser;

s.users(|| vec![ConsoleUser { id: "1".into(), name: "Ann".into(), email: "ann@example.com".into() }]); // from your database
```

## The API

Every call needs the header `X-Lyn-Admin: 1` and, where somebody must sign in, the cookie of a session:

```bash
A=http://127.0.0.1:8080/_lyn/admin/api
curl -c admin.txt -H 'X-Lyn-Admin: 1' -H 'Content-Type: application/json' -d '{"username":"admin","password":"…"}' $A/login
# {"ok":true,"user":{"id":"env-admin","name":"admin","email":"admin","role":"admin"}}
curl -b admin.txt -H 'X-Lyn-Admin: 1' -H 'Content-Type: application/json' -d '{"id":"admin_rpc:delete_order","args":{"id":7}}' $A/invoke
# {"ok":false,"status":422,"error":"There is no order 7","durationMs":0.04}
```

| Call | Does |
| --- | --- |
| `GET schema` | The groups, the items with their fields, and who you are |
| `POST invoke` | Runs an item: `{"id": "admin_rpc:refund", "args": {"id": 7, "cents": 450}}`. The answer is `{"ok": true, "status": 200, "result": ..., "durationMs": ...}` |
| `POST login`, `POST logout` | `{"email" or "username", "password"}` |
| `GET docs` | The Docs tab |
| `GET rbac` | All permissions, roles, groups and users, and whether they are in a database (`dbAvailable`) |
| `POST rbac/roles` | A new role: `{"name": "Support", "permissions": ["orders.*"]}`. With an `id`, changes of one. Answers `{"ok", "role"}` |
| `POST rbac/groups` | A new group: `{"name": "Staff", "roleIds": [2], "memberIds": ["7"]}`. With an `id`, changes of one. Answers `{"ok", "group"}` |
| `POST rbac/permissions` | A new Permission Object: `{"key": "reports.view", "label": "See reports", "category": "Reports"}`. Answers `{"ok", "permission"}` |
| `DELETE rbac/roles`, `rbac/groups`, `rbac/permissions` | `{"id": 2}`, or `{"key": "reports.view"}`. Permissions that your code names stay. Answers `{"ok", "deleted"}` |
| `GET rbac/inspect?userId=7&check=orders.refund` | The roles, groups and permissions of a user, and whether this one is among them |

The id of an item is `admin_rpc:name` for a function with `#[admin]`, `endpoint:GET:/api/admin/orders` for one with a `#[route]`, `rpc:name` for one that pages call, and `registered:id` for what the setup file adds. An error is
`{"ok": false, "error": "..."}`.

Give a user a role directly in code, with `s.permissions.assign_role_to_user`.

The session cookie is `Secure` in production, so `curl` sends it over HTTPS only.

## Common mistakes

| What you see | Cause |
| --- | --- |
| `Missing X-Lyn-Admin header` | A call to the API without it, or its address opened in a browser |
| `Only for the Admin Console` | Not signed in to the Console, or the session has ended |
| `Lyn Admin is restricted to localhost in dev mode unless an ability, authenticator, or guard is configured` | Development without one of the ways to sign in, from another computer, or through a proxy or a tunnel: then the message goes on with the header that says so |
| `Lyn Admin does not answer to Host 'shop.test'. Add LYN_ADMIN_HOSTS=shop.test to .env.` | Another host name than localhost in development, or than the ones that `LYN_ADMIN_HOSTS` lists |
| `This account isn't an administrator's (...)` | An account of `s.open_auth()` without an administrator's role: give it one, or name an ability with `s.admin_ability(...)` |
| `Forbidden` | Your rule in `s.admins(...)` said no, or the user hasn't got the `ability` of the item |
| `Access Control is for administrators and accounts with the 'admin.rbac' permission.` | The user is let in to the Console, but isn't an administrator |
| `Please sign in` for a function that has `#[permission]` | The app's own user is asked: sign in to the app, or use `admin_login` |
