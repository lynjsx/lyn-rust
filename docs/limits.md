# Limits

What version 0.6.0 doesn't do, or does differently than you may expect.

## Markup and state

| | |
| --- | --- |
| Components are rendered by the server only, so their props don't follow the parent's state | [Props](components.md#props), [`context()`](context.md) |
| A component with state can't return a `Result` | [When there is nothing to show](pages.md#when-there-is-nothing-to-show) |
| Handlers have no types for what the browser has beside the event | [The event](browser-stdlib.md#the-event) |

## Rust in the browser

- Only a [part of Rust](browser-stdlib.md#what-works) is translated. The rest is a compile error.
- Numbers are exact up to 2^53.

## Pages

- `<html lang="en">` is fixed.

## Requests

| | Limit |
| --- | --- |
| Server function call | 1 MB, 64 levels of JSON, 100 calls in a batch |
| Other request bodies | 10 MB, unless you allow more; read into memory |
| Form | 1000 parts, 100 files |
| Requests at a time | 512 |
| Live channels | 32 per request; the last 512 events are kept |
| Studio | 50 mails, 50 events, the last 200 requests; none of it in production |
| Rate limit counters | 10,000 |

- Responses are sent whole: no streams, server-sent events or WebSockets. [Live updates](live.md) ask the server from time to time instead.
- HTTP/1.1 without keep-alive, compression or ranges. A web server in front helps.

## Other services

- TLS is the system's: on macOS, connections use TLS 1.2 at most, as its library for C has no 1.3. On Linux it is OpenSSL's, 1.3 included.
- No HTTP/2, no client certificates and no proxy for outgoing requests.

## Database

- SQLite only. One connection, so queries run one after another: a slow one, also one typed into [Studio](studio.md), makes every request wait that needs the database. Studio stops one after ten seconds.
- The builder has no subqueries. Migrations are SQL files.

## Users, jobs, mail

- Roles of `AuthManager` users in the database are those of [`s.permissions`](auth-and-middleware.md#permissions). Session data has to be JSON.
- `#[rate_limit]` counts by address only (IPv6 by the `/64` network), in memory.
- Schedules are in UTC.

## Tools

- The language server shows rustc's errors, but doesn't know the types of Rust: [Editors](editors.md).

## Crates

An app can't add dependencies: `lynrs` writes its `Cargo.toml`, with `lyn-rust` alone in it. A larger change has to come first, for apps to have a `Cargo.toml` of their own. What the standard library and `lyn` don't have, you write yourself, put in a `.rs` file of your own, or run as a
command with `std::process::Command`.

The setup file and other `.rs` files can't call functions of `.lynrs` files by a name that stays the same: put what both need in a `.rs` file.

## Platforms

Made on macOS and Linux. `lynrs build` makes a program for [the system it runs on](building-and-deploying.md#build-on-the-same-system). Windows isn't supported: secrets, sessions
and tokens are made from `/dev/urandom`, and `lynrs new` fails without it.
