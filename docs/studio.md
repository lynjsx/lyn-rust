# Lyn Studio

Studio is a page with development tools at `/_lyn/studio`: SQL, jobs, requests, middleware. `lynrs serve` turns it on outside production. It only answers this computer.

Give it the database and the job queue in the [setup file](getting-started.md#the-setup-file), with `s.db = Some(db.clone());` and `s.queue = Some(queue.clone());`.

## The page

In 0.1.0 several screens expect other data than the app sends:

| Screen | State |
| --- | --- |
| Database: SQL Runner | Works. "Allow write queries" is needed for anything but `SELECT`, `PRAGMA` and `EXPLAIN` |
| Database: Queue & Jobs | The numbers are right, and jobs can be run, retried and removed. The lists of waiting jobs stay empty |
| Profiler | Works, without the SQL of each request |
| Diagnostics | Works: what `lynrs check` says |
| Auth & Middleware | Shows the global middleware. In the route list, names are missing, and "Public" doesn't mean that a route has no guard |
| Overview | The counts are `undefined` |
| Routes & RPC, Database: All Tables, UI & Generator | Don't open, or are empty. Tables look empty too: use the SQL Runner |

The data behind it is complete. Until the page is fixed, ask for it directly.

## The API

```bash
S=http://127.0.0.1:8080/_lyn/studio/api
curl $S/db/tables
# {"connected":true,"driver":"sqlite","tables":[{"name":"notes","rows":1}]}
```

| `GET` | Gives |
| --- | --- |
| `overview` | Version, counts, and the variables in `.env`, with secrets masked |
| `routes` | Pages, endpoints and server functions |
| `middlewares` | Global middleware in order. The guards of routes are only there for `#[auth("ability")]` |
| `db/tables`, `db/rows?table=notes&limit=50` | Tables with their number of rows; rows |
| `migrations` | What [migrations](database.md#migrations) ran, and when |
| `queue` | Numbers, and the failed [jobs](queue-and-schedule.md) with their errors |
| `live` | Numbers about [live updates](live.md) |
| `profiler` | The last 200 requests, and the last 100 SQL statements, each with its time |
| `diagnostics` | What `lynrs check` says |
| `services` | [Services](microservices.md) |
| `ui/catalog` | The [UI components](ui-components.md) |

Calls that change something are `POST`, with the header `X-Lyn-Studio: 1`:

```bash
curl -H 'X-Lyn-Studio: 1' -H 'Content-Type: application/json' -d '{"sql":"SELECT COUNT(*) AS n FROM notes"}' $S/db/query
# {"ok":true,"rows":[{"n":1}]}
```

| `POST` | Body |
| --- | --- |
| `db/query` | `{"sql": "..."}`. For a statement that writes, add `"allowWrite": true` |
| `queue/work` | Runs the jobs that are due, 50 at most |
| `queue/retry`, `queue/forget` | `{"id": 7}`, or `{"all": true}` for all failed ones |
| `profiler/clear` | |
| `ui/add` | `{"name": "Pagination"}` |

Two things are there without doing anything: `migrations/run` and `migrations/rollback`, and the impersonation calls, which don't change who the app thinks you are. To try the app as someone else,
sign in as them, or set the cookie that your `s.user` reads.

## Who can open it

Only a browser on this computer, at `localhost` or `127.0.0.1`. Other addresses, requests through a proxy, other host names and requests from other sites get
`Lyn Studio is restricted to localhost in development mode`. Your middleware and CORS rules don't apply to it. In production it is a 404.
