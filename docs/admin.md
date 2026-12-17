# Admin Console

The admin console is a place for an app's own admin functions at `/_lyn/admin`: lists, forms, CSV imports and actions, taken from functions you mark with `#[admin]`, and the management of roles and
**Permission Objects**.

> **In 0.1.0 the console's page doesn't work.** After signing in it stays at "Loading admin console...", with `Cannot read properties of undefined (reading 'total')` in the browser's console, as it
> expects other data than the app sends. The sign-in page works, and so does everything behind the console: use it from [a page of your own](#a-page-of-your-own) or through [the API](#the-api).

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
| `description`, `icon` | none, `table` | |
| `order` | 100 | Lower comes first |
| `columns` | all | Of a table, separated by commas |
| `confirm` | none | A question before it runs |
| `danger` | `false` | Shown in red |
| `submit_label` | none | The text on the button |
| `auto_load` | `true` | Load when the console opens it |
| `hidden` | `false` | Not in the console. For a function with a `#[route]`, which then answers only who the console lets in |
| `ability` | none | Who sees and runs it: [see below](#who-may-use-it) |

| `kind` | Result |
| --- | --- |
| `table`, `log` | A list of structs |
| `stats`, `detail` | One struct, or a number |
| `chart` | A list with a label and a number each |
| `form`, `action` | A message. The parameters become fields |
| `import` | A message. The text of the CSV file is a parameter |
| `custom` | Anything, shown as JSON |

`parse_csv_rfc4180` reads CSV with quotes and line breaks in fields; its result starts with the header line.

## Who may use it

**A function with `#[admin]` is only for who the console lets in**: through the console, or at a `#[route]` of its own. Others get a 401, `Only for the Admin Console`. Event handlers can't call it
(`LYNRS011`).

With `#[permission]` or `#[auth]` beside it, the app's own user is asked as well, or instead of that at a `#[route]`. `req.user_id` has the user's id.

```rust
// ui/admin/refunds.lynrs
#[admin(group = "Orders", kind = "form", title = "Refund")]
#[permission("orders.refund", label = "Refund orders", group = "Orders")]
pub fn refund(id: i64, cents: i64) -> Result<String, String> {
    Ok(format!("{cents} cents back for order {id}"))
}
```

`ability = "orders.refund"` shows the item only to who has this [permission](auth-and-middleware.md#permissions), or the ability that `s.ability` gives.

### Signing in

| | |
| --- | --- |
| Development, without a password | Open to this computer, and to no other |
| With `LYN_ADMIN_PASSWORD` or `LYN_ADMIN_PASSWORD_HASH` in the environment or `.env` | Everyone must sign in at `/_lyn/admin/login`. In development, programs on this computer can do so without the password: use one to try the sign-in, not to keep someone out |
| Production, without a password or one of the rules below | Closed: `Lyn Admin is disabled in production until a guard, ability, or LYN_ADMIN_PASSWORD is configured` |

An app with users of its own says in the [setup file](getting-started.md#the-setup-file) who of them may come in, in one or more of three ways:

```rust
// in setup()
s.user(|req| req.cookie("who").map(str::to_string));    // your own check

s.admin_ability("console.open");                        // users with this permission, or this ability
s.admins(|req| req.cookie("who") == Some("boss"));      // any rule about the request
s.admin_login(|name, password| {                        // the console's sign-in page: the id of the user, or None
    (name == "ann" && password == "correct horse").then(|| "1".to_string())
});
```

With `admin_login`, the console's functions run for the user whose id it gives.

`LYN_ADMIN_PASSWORD` is one password for all: what you type as email is only a name to show then. The button "Sign in as Local Dev Admin" on the sign-in page doesn't work in
0.1.0. A session lasts eight hours, and ends when the app restarts. After ten attempts in a minute from one address, the next
get a 429.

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

## A page of your own

Event handlers can call admin functions, so an ordinary page does what the console would:

```rust
// ui/pages/office.lynrs
pub fn Office() -> Node {
    let mut orders: Vec<AdminOrder> = state(vec![]);
    let mut csv = state("item,cents\nMug,1200\nSencha,450\n");
    let mut message = state("");

    return (
        <main>
            <h1>Office</h1>
            <button id="load" onClick={|| orders = admin_orders()}>Show orders</button>
            <table>
                {orders.iter().map(|o| (
                    <tr key={o.id}>
                        <td>{o.item}</td>
                        <td>{format!("{:.2}", o.cents as f64 / 100.0)}</td>
                        <td><button onClick={|| if confirm("Delete it for good?") {
                            match delete_order(o.id) { Ok(m) => message = m, Err(e) => message = e }
                            orders = admin_orders();
                        }}>Delete</button></td>
                    </tr>
                ))}
            </table>
            <textarea onMount={|el| el.value = csv} onInput={|e| csv = e.target.value}></textarea>
            <button id="import" onClick={|| {
                match import_orders(csv) { Ok(m) => message = m, Err(e) => message = e }
                orders = admin_orders();
            }}>Import</button>
            <p>{message}</p>
            <p><a href="/_lyn/admin/login" data-reload>Sign in</a></p>
        </main>
    );
}
```

Sign in at `/_lyn/admin/login` first, and then open `/office`. The page itself is open to everyone, and shows nothing without the sign-in: the data comes from the functions.

## Access Control

Roles, groups and Permission Objects decide what `#[permission("...")]`, `permission="..."` and `is_allowed("...")` answer: see [Permissions](auth-and-middleware.md#permissions).

- A **Permission Object** is a permission that your code names, with the label, group and description you give it: `#[permission("orders.refund", label = "Refund orders", group = "Orders")]`. The app collects them at the
  start. A key that stands in markup only, in `permission="..."`, isn't collected: add it with `s.permissions.define(...)`.
- A **role** has a list of permission keys. `orders.*` covers all that start with `orders.`, and `*` all. The role `Administrator`, with `*`, is made at each start.
- A **group** has users and roles. Users are the ids that `s.user` gives, as text.

Changes are kept when the permissions are [in the database](auth-and-middleware.md#permissions) (`attach_db`), and otherwise until the app restarts. Anyone who is let in to the console can change them.

## The API

Every call needs the header `X-Lyn-Admin: 1` and, with a password, the cookie of a session:

```bash
A=http://127.0.0.1:8080/_lyn/admin/api
curl -c admin.txt -H 'X-Lyn-Admin: 1' -H 'Content-Type: application/json' -d '{"password":"…"}' $A/login
# {"ok":true,"identity":"admin"}
curl -b admin.txt -H 'X-Lyn-Admin: 1' -H 'Content-Type: application/json' -d '{"id":"delete_order","args":{"id":7}}' $A/invoke
# {"ok":false,"error":"There is no order 7"}
```

| Call | Does |
| --- | --- |
| `GET schema` | The groups with their items, and who you are |
| `POST invoke` | Runs a function: `{"id": "refund", "args": {"id": 7, "cents": 450}}`. The result is in `data` |
| `POST login`, `POST logout` | |
| `GET rbac` | All permissions, roles and groups |
| `POST rbac/roles` | A new role: `{"name": "Support", "permissions": ["orders.*"]}` |
| `PUT rbac/roles` | Its permissions: `{"id": 2, "permissions": ["orders.refund"]}` |
| `DELETE rbac/roles`, `DELETE rbac/groups` | `{"id": 2}` |
| `POST rbac/groups` | A new group: `{"name": "Staff"}` |
| `POST rbac/groups` with an `action` | `{"action": "addMember", "groupId": 1, "userId": "7"}`, `removeMember`, or `{"action": "assignRole", "groupId": 1, "roleId": 2}` |
| `POST rbac/permissions` | A new Permission Object: `{"key": "reports.view", "label": "See reports", "group": "Reports"}` |
| `GET rbac/inspect?user=7&check=orders.refund` | What a user may do, and whether this is part of it |

Give a user a role directly in code, with `s.permissions.assign_role_to_user`.

The session cookie is `Secure` in production, so `curl` sends it over HTTPS only.

## Common mistakes

| What you see | Cause |
| --- | --- |
| `{"ok":false,"error":"Missing X-Lyn-Admin: 1 header"}` | A call to the API without it, or its address opened in a browser |
| `Only for the Admin Console` | Not signed in to the console, or signed in before the app restarted |
| `Lyn Admin dev mode is restricted to localhost` | Development without a password, from another computer or through a tunnel |
| `Forbidden: missing required item ability` | The user hasn't got the `ability` of the item |
| `Please sign in` for a function that has `#[permission]` | The app's own user is asked: sign in to the app, or use `admin_login` |
