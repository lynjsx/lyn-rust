# Building and Deploying

`lynrs build` makes one program of the app: your Rust, the pages, the browser scripts and the web server, optimized. The server it runs on needs
neither Rust nor `lynrs`.

```bash
lynrs build
# [lynrs] building . (optimized: this takes a while)
# Built /home/ann/shop/dist/app. Run it in the project's folder: it reads .env and serves public/. It runs as in production unless LYN_ENV or APP_ENV says something else
```

The first time it takes half a minute or so, and afterwards only as long as what changed. A small app is a file of about 3 MB. `lynrs build --out
release` puts it in `release/app`. Errors are shown as with `lynrs serve`, and the command then exits with 1.

## What to copy to the server

The program looks for a few files in the folder it is started in:

| File | For |
| --- | --- |
| `lyn.json` | The names of the folder with static files and the kind of navigation. Without it the defaults count |
| `public/` | Static files |
| `.env` | Settings, if you don't set them another way |
| `database/migrations/` | The SQL files, if your setup runs [migrations](database.md#migrations) |
| `database/app.sqlite`, storage folders, ... | The data of the server itself, where `lyn.json`, `DB_PATH` and your setup file say. Relative paths start at the same folder |

The `.lynrs` files and the setup file are in the program. So:

```bash
lynrs build
rm -rf release && mkdir -p release/database
cp dist/app lyn.json release/
cp -r public release/
cp -r database/migrations release/database/   # not database/app.sqlite: it would replace the server's data
rsync -a release/ shop@shop.example.com:/srv/shop/
```

On Debian and Ubuntu, the server needs these libraries of the system:

```bash
apt install libsqlite3-0 libssl3 ca-certificates
```

The first is for the database, unless the app is [built without it](#without-sqlite). The others are for connections to [other services](endpoints.md#calling-other-services) over TLS: OpenSSL 3 (or 1.1.1), and the authorities it trusts. An app that makes none runs without them.

### Build on the same system

`lynrs build` makes a program for the machine it runs on, so build for a Linux server on Linux, for example in [CI](cli.md#checking-in-ci), with a
glibc no newer than the server's. There is no option for another target, but `lynrs` follows the one you set for Cargo (`CARGO_BUILD_TARGET`, or
`build.target` in a Cargo configuration), if you have what it needs to link for it.

## Running

```bash
cd /srv/shop
APP_ENV=production APP_KEY=… ./app --port 8080
# Lyn-Rust (production) on http://127.0.0.1:8080
#   Admin:  http://127.0.0.1:8080/_lyn/admin
```

| | Default |
| --- | --- |
| `--host`, or `APP_HOST` | `127.0.0.1` |
| `--port`, or `APP_PORT` | `8080` |

The program runs in production mode, and doesn't start without an `APP_KEY`, unless `APP_ENV` or `LYN_ENV` says something else, in the environment or in `.env`. The `.env` of a new app says `APP_ENV=development`: with that
the program has Studio and an open admin console for requests from the same computer, so don't copy it to a server. As a systemd service:

```ini
[Service]
WorkingDirectory=/srv/shop
ExecStart=/srv/shop/app
Environment=APP_ENV=production APP_PORT=8080
EnvironmentFile=/etc/shop.env
Restart=always
User=shop

[Install]
WantedBy=multi-user.target
```

`/etc/shop.env` holds `APP_KEY=…` (make one with `openssl rand -hex 32`) and other secrets, readable by root only. The user `shop` must be able to
write to the database's folder.

`GET /_lyn/health` answers `{"ok":true,"status":"healthy"}`, for monitoring.

## HTTPS and the proxy

The program speaks plain HTTP/1.1, and closes the connection after each answer. Put a web server in front for HTTPS. With Caddy:

```text
shop.example.com {
    reverse_proxy 127.0.0.1:8080
}
```

With nginx, inside the `server` block that has your certificate:

```text
client_max_body_size 10m;
location / {
    proxy_pass http://127.0.0.1:8080;
    proxy_set_header Host $http_host;
    proxy_set_header X-Forwarded-For $proxy_add_x_forwarded_for;
    proxy_set_header X-Forwarded-Proto https;
}
```

The `Host` must be the one the browser sent. With another one, server functions and forms answer `Cross-site RPC request refused`.

Then tell the app to believe the proxy's headers, with a variable in `.env` or the service. Without it, all visitors have the proxy's address, so they share every
[rate limit](auth-and-middleware.md#rate-limits), and the app doesn't know that they use HTTPS:

```text
LYN_TRUSTED_PROXIES=127.0.0.1
```

Several are separated by commas, and a range is written as `10.0.0.0/8`. In the setup file, `s.app.trusted_proxies` is the same list.

## What production mode changes

| | Development | Production |
| --- | --- | --- |
| Studio, `/_lyn/hmr` | On, for this computer | 404 |
| Errors in a page | The message, the file and the line, for this computer | `500 Internal Server Error` |
| Errors in a server function or an endpoint that aren't for the visitor | The same | `Internal Server Error` |
| `APP_KEY` | Any | At least 32 bytes, or the app doesn't start: `Signing secret must be at least 32 bytes in production (got 5)` |
| Admin console | Open on this computer | 403 until there is a [password](admin.md#signing-in) |
| Session cookie of `AuthManager` | `Secure` when the request is HTTPS | Always `Secure`, so signing in over plain HTTP doesn't work. `SESSION_SECURE_COOKIE=false` changes that, for a trial on your own network |

The message and the place of every such error are in the program's output in both, so `journalctl -u shop` shows them.

## Static files

Files in `public/` are sent with `Cache-Control: public, max-age=3600`: a changed stylesheet may be seen an hour late. Give it a new address when it
changes, from the layout:

```rust
// ui/pages/layout.lynrs
pub fn Layout(children: Node) -> Node {
    Page::head(<link rel="stylesheet" href="/style.css?v=2" />);
    return (<main>{children}</main>);
}
```

Files are read whole for each request, without `ETag`, ranges or compression. Let the web server in front send large ones.

## One process

A request gets a thread of its own, up to 512 at a time (the next ones get a 503 or wait). An app uses all processor cores.

A panic in a page, a function, a job or a task is an error of that one thing, and the server goes on. A `Mutex` of yours that was locked meanwhile is *poisoned*: `lock().unwrap()` panics from then on, for everybody. For what many requests
share, write `lock().unwrap_or_else(|e| e.into_inner())`. Running out of memory or of stack ends the whole program, and with `panic = "abort"` every panic does. `lynrs` doesn't set that, but `CARGO_PROFILE_RELEASE_PANIC` or `~/.cargo/config.toml` may. So
let the service start the program again, as `Restart=always` does above.

What is in memory is gone after a restart, and isn't shared with other processes: rate limits, `Cache::memory`, the events of [`live()`](live.md#several-processes) in an app without a database, and the sessions of an `AuthManager` without a
[database](auth-and-middleware.md#sign-in). Run one process, or [split](microservices.md) it. For an update, replace
the file and restart the service; there is no graceful shutdown, so requests that are running are cut off, and jobs run again
([after a minute](queue-and-schedule.md#when-the-app-stops)).

## Without SQLite

An app that has no database can do without the library. Install `lynrs` without its default feature, and it builds apps without it:

```bash
cargo install --path lyn-rust --no-default-features
```

`Connection::open_sqlite` then fails with `SQLite feature is disabled; cannot open 'data.db'`.

## Serving without building

`APP_ENV=production lynrs serve` also runs an optimized app, for a trial. It needs Rust and the framework's sources on the server.
