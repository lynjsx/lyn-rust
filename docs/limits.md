# Limits

What version 0.1.0 doesn't do, or does differently than you may expect.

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

- One layout for all pages. For a part of the site with a frame of its own, use a component: [The layout](pages.md#the-layout).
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

## Other services

- **No TLS**: the server can't reach `https://` addresses, as TLS would need a library that Lyn doesn't have yet. So OAuth with the usual providers, S3 at Amazon or Cloudflare, and the mail services only work through a proxy:
  [Calling other services](endpoints.md#calling-other-services). The browser can reach them, with [`call()`](components.md#requests-call).

## Database

- SQLite only. One connection, so queries run one after another.
- The builder has no joins, no parentheses and no `GROUP BY`; `Schema` has few column types.

## Users, jobs, mail

- Users and sessions of `AuthManager` are [in memory](auth-and-middleware.md#sign-in), so a restart signs everyone out. Keeping them in the database is too big a change for this version.
- No middleware for single routes. `#[rate_limit]` counts by address only.
- Schedules are in UTC. Pages that follow a job with `live()` hear only of jobs that [their own process](queue-and-schedule.md#who-does-the-jobs) does.
- Mail goes to a server without encryption, so to one on the same machine: [Mail](mail.md).

## Tools

- The VS Code extension has no language server client, and the language server doesn't know Rust errors: [Editors](editors.md).

## Crates

An app can't add dependencies: `lynrs` writes its `Cargo.toml`, with `lyn-rust` alone in it. A larger change has to come first, for apps to have a `Cargo.toml` of their own. What the standard library and `lyn` don't have, you write yourself, put in a `.rs` file of your own, or run as a
command with `std::process::Command`.

The setup file and other `.rs` files can't call functions of `.lynrs` files by a name that stays the same: put what both need in a `.rs` file.

## Platforms

Made on macOS and Linux. `lynrs build` makes a program for [the system it runs on](building-and-deploying.md#build-on-the-same-system). Windows isn't supported: secrets, sessions
and tokens are made from `/dev/urandom`, and `lynrs new` fails without it.
