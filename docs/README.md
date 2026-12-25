# Documentation

The guides for Lyn Rust 0.6.1. New here? Read [Getting Started](getting-started.md), then [Components](components.md) and [Pages](pages.md), and keep [Limits](limits.md) at hand: this is a
preview.

## Start

| Guide | About |
| --- | --- |
| [Getting Started](getting-started.md) | Install, a first page, the setup file, `.env` |
| [Project Structure](project-structure.md) | The folders, every key of `lyn.json`, what `lynrs new` writes, upgrading an older project |
| [Snippets](snippets.md) | Short recipes to copy |
| [Command Line](cli.md) | Every `lynrs` command, and checks for CI |

## Pages and components

| Guide | About |
| --- | --- |
| [Components](components.md) | Markup, state, conditions, events, server functions, drag and drop; the error codes |
| [Pages, Layouts and Navigation](pages.md) | URLs, parameters, titles, the layout, 404 |
| [Shared Context](context.md) | State that several components share |
| [Rust in the Browser](browser-stdlib.md) | What handlers can use, and what to write instead of the rest |
| [UI Components](ui-components.md) | The kit; a table, a dialog and tabs to copy; layers |

## Server

| Guide | About |
| --- | --- |
| [JSON Endpoints and Validation](endpoints.md) | `#[route]`, requests, responses, `validate`, CORS, calling other services |
| [Database](database.md) | SQLite, queries, transactions, migrations, models |
| [Cache](cache.md) | Memory, a table, Redis |
| [Uploads and Storage](uploads-and-storage.md) | Checking files, disks, links that expire, S3 |
| [Mail](mail.md) | Components as mail, and where it goes |
| [Auth, Permissions and Middleware](auth-and-middleware.md) | Sign-in, guards, roles, tokens, rate limits, cookies |
| [Admin Console](admin.md) | `/_lyn/admin`, `#[admin]`, signing in, roles and Permission Objects |
| [Security](security.md) | What to check first, headers, secrets |

## Live and background

| Guide | About |
| --- | --- |
| [Live Updates](live.md) | `live()` and `publish()` |
| [Jobs and Schedules](queue-and-schedule.md) | Background jobs with progress, tasks at set times, events |
| [Microservices](microservices.md) | Running some functions in another process |

## Working with it

| Guide | About |
| --- | --- |
| [Hot Reloading](hot-reloading.md) | What `lynrs serve` picks up |
| [Lyn Studio](studio.md) | Components, SQL, migrations, jobs, live events, scheduled tasks, mail, cache and requests while developing |
| [Editors](editors.md) | The language server, the Lyn extension for VS Code, Neovim, Helix |
| [Testing](testing.md) | Tests beside the code, `AppTester` |
| [Building and Deploying](building-and-deploying.md) | One program, what to copy, production mode |
| [Limits](limits.md) | What this version doesn't do |
| [Benchmark](laravel-benchmark.md) | Requests per second, CPU and memory, beside Laravel for Rust |
