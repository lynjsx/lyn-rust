# Lyn Studio

Studio is a page with development tools at `/_lyn/studio`. `lynrs serve` turns it on outside production. It only answers this computer.

It shows the database and the job queue that the [setup file](getting-started.md#the-setup-file) opens with `s.open_db()` and `s.open_queue()`. For ones that you open yourself, set `s.db = Some(db.clone());` and
`s.queue = Some(queue.clone());`.

## The page

| Screen | What it is for |
| --- | --- |
| Overview | How many pages, endpoints, functions and tables there are, requests with an error, problems in the code, and the variables of `.env`. The value of a secret (a key with `SECRET`, `KEY`, `PASS`, `TOKEN`, `AUTH`, `PRIVATE`, `CREDENTIAL`, `DSN` or `COOKIE` in it) comes with its middle hidden (`sk_l••••••••3f9a`; values under 8 characters are hidden whole). **Unmask** shows the full value and **Copy** copies it; both fetch it then from `POST env/reveal`, which only Studio's own page can call and which only gives values loaded from `.env`, not the process environment |
| Routes & Functions | Every page, endpoint, function for the browser and function of the [Admin Console](admin.md): its path, its file, what guards it, and whether it is open to everyone. Also the middleware, and a form that calls a function |
| Components | The [component graph](#the-component-graph): every component with its props, what it renders, the pages and their layouts, and who reads or changes each context |
| Database | Tables with their columns and first rows, an SQL prompt whose result shows as a table, one column per field (`NULL` marked, JSON values shown inline; **JSON** shows the raw response), and [migrations](database.md#migrations): run them, or undo the last batch. "Allow statements that write" is needed for anything but `SELECT`, `PRAGMA` and `EXPLAIN` |
| Jobs | The latest 200 [jobs](queue-and-schedule.md) with their progress and errors. Run the waiting ones, try failed ones again, or remove them |
| UI Kit | The [UI components](ui-components.md), to copy into the project, and a form that writes a [page for a table](cli.md#make) |
| Profiler | The last 200 requests: status, time, user, the function that was called, and the SQL that each one ran. It starts empty after each rebuild |
| Diagnostics | What `lynrs check` says |

"Open to everyone" means that no attribute guards the function. A function can still look at the user itself.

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

The page gets its data from an API that you can use too:

```bash
S=http://127.0.0.1:8080/_lyn/studio/api
curl $S/db/tables
# {"connected":true,"tables":[{"name":"notes","rows":1,"columns":["id","text"]}]}
```

`GET`: `overview` (its `env` is a list of `{"key", "value", "masked"}`), `routes`, `graph`, `db/tables`, `db/rows?table=notes&limit=50`, `migrations`, `queue`, `live` (numbers about [live updates](live.md)), `profiler`, `ui/catalog` and `diagnostics`.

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

Calls that change something are `POST`, with the header `X-Lyn-Studio: 1`:

```bash
curl -H 'X-Lyn-Studio: 1' -H 'Content-Type: application/json' -d '{"sql":"SELECT COUNT(*) AS n FROM notes"}' $S/db/query
# {"ok":true,"rows":[{"n":1}]}
```

| `POST` | Body |
| --- | --- |
| `db/query` | `{"sql": "..."}`. For a statement that writes, add `"allowWrite": true` |
| `env/reveal` | `{"key": "APP_KEY"}`. Gives `{"key", "value"}` for a variable loaded from `.env`, or 404 |
| `migrations/run`, `migrations/rollback` | |
| `queue/work` | Runs the jobs that are due, at most 50 of each queue |
| `queue/retry`, `queue/forget` | `{"id": 7}`, or `{"all": true}` for all failed ones |
| `profiler/clear` | |
| `ui/add` | `{"name": "Pagination"}` |
| `ui/crud` | `{"name": "product", "fields": "title price:float"}` |

## Who can open it

Only a browser on this computer, at `localhost` or `127.0.0.1`. Other addresses, requests through a proxy, other host names and requests from other sites get
`Lyn Studio is restricted to localhost in development mode`. Your middleware and CORS rules don't apply to it. In production it is a 404.
