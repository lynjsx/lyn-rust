# Limits

What version 0.1.0 doesn't do, or does differently than you may expect. Known errors are marked **bug**.

## Markup and state

| | |
| --- | --- |
| `<select>` and `<textarea>` don't show their first value (**bug**) | [Select and textarea](components.md#select-and-textarea) |
| Components are rendered by the server only, so their props don't follow the parent's state | [Props](components.md#props), [`context()`](context.md) |
| A component with state can't return a `Result` | [When there is nothing to show](pages.md#when-there-is-nothing-to-show) |
| `match` with `Ok` and `Err` on a server function without a `Result` compiles, and fails in the browser (**bug**) | [Errors](components.md#errors) |
| No requests to other addresses, no uploads and no timers of its own in a handler | [The event](browser-stdlib.md#the-event) reaches some of it |

## Rust in the browser

- Only a [part of Rust](browser-stdlib.md#what-works) is translated. The rest is a compile error.
- `unwrap_or_else(|| ...)` with a closure that reads nothing, as in `x.unwrap_or_else(|| 3)`, doesn't compile (**bug**): use `unwrap_or(3)`.
- A `Json` can be looked into in handlers only. Use structs.
- `eq_ignore_ascii_case` also ignores the case of other letters (**bug**).
- Numbers are exact up to 2^53.

## Pages

- The first page that fits wins, so `/blog/new` in a file beside `/blog/[slug]` is never reached (**bug**): [Choosing the URL yourself](pages.md#choosing-the-url-yourself).
- Text parameters aren't decoded: `%20` stays (**bug**): [Parameters](pages.md#parameters).
- One layout for all pages. A second one replaces the first or is ignored, without a message (**bug**): [The layout](pages.md#the-layout).
- No pattern for several segments. `<html lang="en">` is fixed.

## Requests

| | Limit |
| --- | --- |
| Server function call | 1 MB, 64 levels of JSON, 100 calls in a batch |
| Other request bodies | 10 MB, unless you allow more; read into memory |
| Form | 1000 parts, 100 files |
| Requests at a time | 512 |
| Live channels | 32 per request; the last 512 events are kept |
| Rate limit counters | 10,000 |

- Responses are sent whole: no streams, server-sent events or WebSockets. [Live updates](live.md) ask the server from time to time instead.
- HTTP/1.1 without keep-alive, compression or ranges. A web server in front helps.
- `HEAD` requests get a body (**bug**).

## Other services

- **No TLS**: `https://` addresses can't be reached. So OAuth with the usual providers, S3 at Amazon or Cloudflare, and the mail services only work through a proxy:
  [Calling other services](endpoints.md#calling-other-services).
- Answers in chunks aren't put together (**bug**).

## Database

- SQLite only. One connection, so queries run one after another.
- The builder has no joins, no parentheses and no `GROUP BY`; `Schema` has few column types.
- No command for migrations: [run them in the setup file](database.md#migrations).

## Users, jobs, mail

- Users and sessions of `AuthManager` are [in memory](auth-and-middleware.md#sign-in). A restart signs everyone out.
- Signing in takes about four seconds in a development build.
- No middleware for single routes. `#[rate_limit]` counts by address only.
- Jobs run in the app itself; one that takes longer than a minute can be [started twice](queue-and-schedule.md#when-the-app-stops). Schedules are in UTC.
- Mail goes to a server without encryption, so to one on the same machine. No names beside addresses, no `Date` header: [Mail](mail.md).

## Tools

- The admin console's page doesn't work (**bug**). Its sign-in page, its functions and its API do: [Admin Console](admin.md).
- Several screens of Studio don't work (**bug**): [Studio](studio.md#the-page).
- `lynrs migrate`, `schedule:*`, `queue:*`, `test`, `make:model`, `make:job` and `make:mail` [don't do what they say](cli.md#commands-that-dont-work-yet) (**bug**).
- A `lyn.json` with a typo is ignored without a message (**bug**): [Configuration](getting-started.md#configuration-lynjson).
- The VS Code extension has no language server client, and the language server doesn't know Rust errors: [Editors](editors.md).

## Crates

An app can't add dependencies: `lynrs` writes its `Cargo.toml`, with `lyn-rust` alone in it. What the standard library and `lyn` don't have, you write yourself, put in a `.rs` file of your own, or run as a
command with `std::process::Command`.

## The bundled examples

The apps in `examples/` are older than the way apps are built now. Their server functions are part of `lynrs` itself (`"demo"` in their `lyn.json`), and their markup has shorthands that aren't Rust. They show what an app can look like; don't
copy their code.

## Platforms

Made on macOS and Linux. `lynrs build` makes a program for [the system it runs on](building-and-deploying.md#build-on-the-same-system). Windows isn't supported: secrets, sessions
and tokens are made from `/dev/urandom`, and `lynrs new` fails without it.
