# Benchmark: Lyn Rust and Laravel for Rust

Requests per second, CPU and memory of two small apps that give the same answers, one in Lyn Rust and one with the [laravel-rust](https://crates.io/crates/laravel-rust) crate. Measured on 25 December 2026.

**The figures for Lyn Rust are of a development version, not of a release.** It keeps connections open, reads SQLite over several connections and keeps prepared statements ready. Version 0.6.1 and older do none of
that and are much slower: see [Released versions](#released-versions).

In short:

- Lyn Rust uses 28 to 46% less CPU per request, and less memory.
- It served 1.4 to 1.7 times as many requests per second in the steadier of two runs. The machine was busy, so take that as a rough proportion.
- At full speed its slowest answers on pages take longer than Laravel's.

## What a request does

| Case | Work |
| --- | --- |
| Page, 50 rows from an array | Routing and templates |
| Page, 50 rows from SQLite | Reads 50 rows into structs and renders them |
| JSON POST | Validates the body, reads one row, answers in JSON |

Before the timing, the runner checks that both apps give the same markup and the same JSON, and that both refuse bad input with a 422. Sessions are left out: Lyn Rust has them for signed-in users only, so there is nothing equal to
compare. No answers or query results are cached.

## CPU and memory

These hardly depend on what else the computer does. A second run gave the same CPU per request within 3%.

| | Lyn Rust | Laravel for Rust |
| --- | ---: | ---: |
| CPU per request, page from an array | 56 µs | 104 µs |
| CPU per request, page from SQLite | 100 µs | 139 µs |
| CPU per request, JSON POST | 34 µs | 57 µs |
| Memory after start | 2.6 MB | 9.2 MB |
| Memory at full speed, highest | 14.9 MB | 20.7 MB |
| Program file | 6.1 MB | 35.2 MB |

## Requests per second

Median of 5 rounds, with the lowest and the highest. No request failed.

| Case | Lyn Rust | Laravel for Rust | Lyn / Laravel |
| --- | ---: | ---: | ---: |
| Page, 50 rows from an array | 86,037 (76,702–97,231) | 50,382 (49,049–59,570) | 1.7 |
| Page, 50 rows from SQLite | 60,650 (58,100–61,827) | 38,978 (27,180–45,321) | 1.6 |
| JSON POST | 125,693 (63,237–136,927) | 88,101 (62,030–93,505) | 1.4 |

Other programs kept the computer busy (a load of 21 to 30 on 10 cores). In a second run the load went up to 39, and the figures of one case differed up to 16 times between rounds. Its medians, for Lyn and Laravel: 74,323 and 31,338 for the
page from an array, 45,628 and 20,062 for the page from SQLite, and 58,015 and 93,312 for the JSON POST. So **Laravel was ahead on the JSON POST in that run**.

## How long an answer takes

At full speed, in the first run:

| Case | | Half of the answers within | 99% within |
| --- | --- | ---: | ---: |
| Page, 50 rows from an array | Lyn Rust | 0.16 ms | 75 ms |
| | Laravel for Rust | 0.52 ms | 38 ms |
| Page, 50 rows from SQLite | Lyn Rust | 0.27 ms | 116 ms |
| | Laravel for Rust | 0.68 ms | 37 ms |
| JSON POST | Lyn Rust | 0.10 ms | 36 ms |
| | Laravel for Rust | 0.29 ms | 43 ms |

Lyn's usual answer comes sooner, but **its slowest 1% on pages take two to three times as long**. The likely reason is that each connection has a thread of its own: with 32 of them on a busy computer, some wait long for a core. In a short trial with
4 and 8 connections, the 99% mark was mostly below 2 ms for both.

## Released versions

Lyn Rust 0.6.0 closes the connection after each answer, and all requests share one database connection. Measured earlier the same day, **Laravel for Rust served 1.8 to 3.2 times as many requests**:

| Requests per second | Lyn Rust 0.6.0 | Laravel for Rust |
| --- | ---: | ---: |
| Page, 50 rows from an array | 33,324 | 60,191 |
| Page, 50 rows from SQLite | 17,259 | 46,269 |
| JSON POST | 28,108 | 88,879 |

Lyn ran without macOS's allocator for small blocks (`MallocNanoZone=0`) there, which made it faster. The two columns come from two runs a few minutes apart.

## How it was measured

- Apple M5 (10 cores), 16 GB, macOS 26.7.1, Rust 1.99.0, laravel-rust 0.5.0. Both apps built with Cargo's default release profile and run in production mode, with the system's default settings.
- `wrk -t3 -c32` for 3 seconds a round, connections kept open, on the same computer as the apps. Rounds alternate between the two and change their order, so that other work hits both alike.
- CPU and memory are read from the system's own counters for the app's process.
- Both pages have the same content. Laravel's is 8,792 bytes and Lyn's 3,396, because Laravel's templates keep their white space.
- Not measured: Linux, a quiet server, PostgreSQL or MySQL, writing to the database.

Your app will give other figures. Measure it with your own pages before you choose.
