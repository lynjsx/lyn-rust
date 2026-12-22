# Lyn Studio

Studio is a page with development tools at `/_lyn/studio`. `lynrs serve` turns it on outside production. It only answers this computer. Its page is the same in every Lyn port.

It shows the database and the job queue that the [setup file](getting-started.md#the-setup-file) opens with `s.open_db()` and `s.open_queue()`, and the cache that it made last. For ones that you open yourself, set
`s.db = Some(db.clone());`, `s.queue = Some(queue.clone());` or `s.cache = Some(cache.clone());`.

## The page

| Tab | What it is for |
| --- | --- |
| Overview | How many components, pages, endpoints, functions and tables there are, how long the last build took, and requests with an error. **Cache**: the keys with their size and the time left (never the values), **Forget** for one and **Flush** for all. **Environment**: the variables of `.env`. The value of a secret (a key with `SECRET`, `KEY`, `PASS`, `TOKEN`, `AUTH`, `PRIVATE`, `CREDENTIAL`, `DSN` or `COOKIE` in it) comes with its middle hidden (`sk_l••••••••3f9a`; values under 8 characters are hidden whole). **Unmask** shows the full value and **Copy** copies it; both fetch it then from `POST env/reveal`, which only Studio's own page can call and which only gives values loaded from `.env`, not the process environment |
| Routes & RPC | Every page, endpoint and function for the browser: its path, its parameters, its file, and the attributes that guard it. A form that calls a function, with its answer and time. The [services](microservices.md) that this process knows |
| Components | The [component graph](#the-component-graph): every component with its props, what it renders, the pages and their layouts, and who reads or changes each context |
| Auth & Middleware | [Acting as another account](#acting-as-another-account), the middleware around every request, and a table of what guards each page, endpoint and function |
| Database | Tables with their columns and rows, page by page. An SQL prompt whose result shows as a table, one column per field (`NULL` marked, JSON values shown inline; **JSON** shows the raw response). It runs one statement that reads; "Allow write queries" is needed for any other. [Migrations](database.md#migrations): run them, or undo the last batch. [Jobs](queue-and-schedule.md) with their progress and errors: run the waiting ones, try failed ones again, or remove them |
| UI & Generator | The [UI components](ui-components.md), to copy into the project; the [Online Explorer](#components-of-others); a form that writes a [page for a table](cli.md#make); and components as bundles, to take from one project to another |
| Profiler | The last 200 requests: status, time, user, the function that was called, its parameters and the SQL that each one ran, without passwords and the like. It starts empty after each rebuild |
| Diagnostics | What `lynrs check` says |

A function without an attribute can still look at the user itself: "Public" means that no attribute guards it.

## Acting as another account

Auth & Middleware lists up to 50 accounts: those of `s.open_auth()`, the ones that `s.users(...)` gives, or those of a table `users`. Click one, and the app treats this browser as that account, until **Stop Impersonating**:
`auth.user(req)`, `req.user_id`, `#[auth]` and `#[permission]` answer for it. It works on this computer in development only, with a signed cookie, and signs nobody in or out.

Guards, `req.user_id` and what `s.user` answers follow by themselves. Code of yours that reads a cookie or a session itself asks for it first:

```rust
// ui/actions/who.lynrs
pub fn customer(req: &Request) -> Option<String> {
    req.acting_as().or_else(|| req.cookie("customer")).map(str::to_string)
}
```

## Components of others

The Online Explorer shows the components that a repository on GitHub shares: by default `lynjsx/rust-components`, which is empty so far, or one that you name. Its page has the list, the code, the documentation and a demo of
each. Read the code before you install a component: it becomes part of your app.

A demo is somebody else's code, built and run on your computer. It is a program of its own, in a temporary folder that is removed afterwards, and gets nothing of the app's `.env` or environment. It has four minutes to build, ten seconds to run
and 5 MB for its page; then everything it started is ended. The page is shown in a sandboxed frame without access to Studio or the app. That isn't a container: the program runs as you, so it could read your files and use the network.
Studio asks before it runs a demo of a repository other than the default one: only say yes to code you trust.

A branch can move between the moment you look and the moment you install, so each call first asks which commit the branch is at, and reads the files of that commit. `lyn-ui.lock.json` beside `lyn.json` records what was
installed: repository, branch, commit, and the SHA-256 of what was read and written. Commit it with your code. The same commit must give the same bytes later, or nothing is written.

## The component graph

The Components screen draws the app's components as boxes: the pages (with their address), the [layouts](pages.md#the-layout) and the
other components, in columns from the pages to what they render.

- **What renders what**: an arrow goes from a component to each component in its markup, also those inside `{...}`, closures
  and attributes, labelled with the props it gives (`title, count, children`). A layout's dashed arrow points to the pages it is around.
- **Contexts**: [shared context](context.md) (`let mut cart = context("cart", vec![]);`) and the request's values on the server
  (`req.context("plan")`) are round boxes. An orange arrow comes from each component that changes a context (a handler or other
  code gives it a value, or calls `push`, `insert` and the like on it, as the compiler sees it), and from the setup file for
  `s.context(...)` and `s.server_context(...)`. A dotted one goes to each component that only reads it.
- Click a box for its details: the props with their types (an `Option` one can be left out, and is `None` then), what it
  renders with which props, who renders it (and a prop they leave out), the layouts around it, and its contexts. Click a
  context to see who changes it and who reads it.
- The list on the left filters by name, address or file; scroll to zoom and drag to move. Components that nothing renders, and
  files that couldn't be read, are listed when nothing is selected.

It is read with the compiler of `lynrs check`, from the files as they are now: a file with a syntax error is listed under
problems, and the rest is still drawn. Components are known by their name; two components of one name (not `pub`, in two files)
by `file::Name`.

## The API

The page gets its data from an API that you can use too. It is the same in every Lyn port.

```bash
S=http://127.0.0.1:8080/_lyn/studio/api
curl $S/db/tables
# {"connected":true,"driver":"sqlite","tables":[{"name":"notes","rows":1,"columns":[{"name":"id",...},{"name":"text",...}]}]}
```

`GET`: `overview`, `routes`, `graph`, `services`, `middlewares`, `impersonation`, `db/tables`, `db/rows?table=notes&page=1&perPage=25`, `migrations`, `queue`, `cache`, `profiler`, `ui/catalog` and `diagnostics`.

`graph` answers the component graph, in the same shape as every Lyn port:

```json
{"components": [{"id": "Index", "name": "Index", "file": "ui/pages/index.lynrs", "line": 3, "kind": "page", "route": "/",
   "layouts": ["Layout"],
   "props": [{"name": "req", "type": "&Request", "required": true, "default": null}],
   "renders": [{"component": "Card", "tag": "Card", "props": ["title", "children"], "line": 6}],
   "contexts": [{"id": "client:cart", "key": "cart", "kind": "client", "access": "write", "variable": "cart"}]}],
 "contexts": [{"id": "client:cart", "key": "cart", "kind": "client", "default": "vec![]", "readers": ["Layout", "Index"], "writers": ["Index"]}],
 "problems": [{"file": "ui/components/broken.lynrs", "line": 2, "message": "..."}]}
```

`kind` is `page`, `layout` or `component`; a context's `kind` is `client` (`context()`) or `server` (`req.context()`); `default`
is the first value as written, and an `Option` prop's is `None`. A tag that is no component of the app has `"component": null`.

A number that JavaScript can't hold (more than 2^53) comes as text. `db/tables` has an `error` for a table that can't be read, and the others are all there.

Calls that change something are `POST`, with the header `X-Lyn-Studio: 1`. The body is a JSON object: anything else is a 400, and a field of a wrong type a 422 that names it:

```bash
curl -H 'X-Lyn-Studio: 1' -H 'Content-Type: application/json' -d '{"sql":"SELECT COUNT(*) AS n FROM notes"}' $S/db/query
# {"type":"select","rows":[{"n":1}],"count":1,"durationMs":0.08}
```

| `POST` | Body |
| --- | --- |
| `impersonation/start`, `impersonation/stop` | `{"id": "7"}` or `{"email": "ann@example.com"}` to start |
| `env/reveal` | `{"key": "APP_KEY"}`. Gives `{"key", "value"}` for a variable loaded from `.env`, or 404 |
| `db/query` | `{"sql": "..."}`. For anything but one statement that reads, add `"allowWrite": true`: several run one after another, up to the first that fails, and a transaction without its `COMMIT` is rolled back |
| `migrations/run`, `migrations/rollback` | |
| `queue/work` | `{"queue": "mail", "maxJobs": 25}`: runs jobs that are due. Without a queue, of all of them |
| `queue/retry`, `queue/forget` | `{"id": 7}`, or `{"all": true}` for all failed ones |
| `cache/forget`, `cache/flush` | `{"key": "teas"}` to forget one |
| `profiler/clear` | |
| `ui/add` | `{"name": "Pagination"}`; `"force": true` writes over a file |
| `ui/crud` | `{"model": "product", "fields": "title price:float", "auth": true}`, without `fields` for a table that is there |
| `ui/export`, `ui/install` | `{"file": "ui/components/Price.lynrs"}`; `{"bundle": "..."}` |
| `ui/remote/install` | `{"file": "...", "commit": "..."}` |

`GET ui/remote`, `ui/remote/preview?file=...` and `ui/remote/demo?...` read from GitHub, so they need the header too (the demo, which is shown in a frame, `Sec-Fetch-Site: same-origin`). An error is `{"error": "..."}`.

## Who can open it

Only a browser on this computer, at `localhost` or `127.0.0.1`. Other addresses, other host names and requests from other sites get a 403. For another name that leads to this computer, such as
`my-app.test` in `/etc/hosts`, put `LYN_STUDIO_HOSTS=my-app.test` in `.env`. Your middleware and CORS rules don't apply to it. In production it is a 404.

A tunnel (ngrok, cloudflared) or a proxy on this computer connects from `127.0.0.1` for visitors anywhere. Studio is closed to a request whose headers name another address (`X-Forwarded-For`, `X-Real-IP`, `CF-Connecting-IP`,
`Forwarded` and others like them) or another host (`X-Forwarded-Host`), at a name in `LYN_STUDIO_HOSTS` too. `LYN_TRUSTED_PROXIES` changes nothing about it: what counts is the address that connected.

**What passes on no address opens Studio to everyone it lets in**, because nothing tells its visitors from you: a raw TCP forward (`ssh -R`, `ngrok tcp`, a port forwarded in a router), or a proxy that isn't set to pass the address on, such as nginx with
only `proxy_pass`. Never put one in front of a development server that others can reach. A proxy needs these lines (Apache passes the address on by itself; add `ProxyPreserveHost On`):

```nginx
proxy_set_header Host $host;
proxy_set_header X-Forwarded-For $proxy_add_x_forwarded_for;
```

To use Studio on a remote machine, bring its port to your own computer (`ssh -L 8080:127.0.0.1:8080 ...`) and open `http://localhost:8080/_lyn/studio`.
