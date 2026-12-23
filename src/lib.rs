//! **Lyn-Rust (`.lynrs`)** — Zero-dependency full-stack JSX-in-Rust reactive web framework.
//!
//! Full parity with Lyn PHP (`phpeir`) including:
//! - Reactive `.lynrs` JSX compiler (0 bytes JS on static pages, fine-grained `lyn.js` hydration on islands,
//!   tree-shaken `__pe.rust.*` stdlib helpers, VLQ v3 Source Maps)
//! - Direct Server Functions (RPC) with zero `async`/`await`, batching, strict typing, CSRF, and `--split` Mesh
//! - Realtime `live()` subscriptions (DB write hooks, ETag 304, native SSE, Redis RESP2, Mercure) + `EventBus`
//! - Native SQLite3 C-ABI driver, multi-dialect QueryBuilder, Transactions/Savepoints, Schema, Migrator, ActiveRecord ORM
//! - Durable Job Queue with live progress & owner-authorized guards, 5-field Cron Scheduler
//! - Multipart Uploads (`UploadedFile` with magic-byte sniffing), LocalDisk (signed URLs) & pure-Rust AWS SigV4 `S3Disk`
//! - Mailer (`.lynrs` HTML emails, SMTP smuggling-hardened, Resend/Postmark/Mailgun HTTP APIs, `Mailer::fake()`)
//! - Auth, PBKDF2-HMAC-SHA256, Sessions, Revocable Tokens, OAuth 2.0 PKCE S256, Fail-Closed Validation, Granular RBAC (7 SQL tables)
//! - Application Admin Console (`/_lyn/admin` — 9 renderers, CSV Import, Access Control RBAC) & Lyn Studio (`/_lyn/studio`)
//! - Built-in LSP 3.17 stdio server (`lynrs lsp`), `AppTester` & `BrowserSession`, and common hardening baseline (H-01..H-35).

pub mod admin;
pub mod auth;
pub mod cache;
pub mod cli;
pub mod compiler;
pub mod config;
pub mod core;
pub mod crypto;
pub mod dates;
pub mod db;
pub mod dev;
pub mod http;
pub mod json;
pub mod live;
pub mod lsp;
pub mod mail;
pub mod native;
pub mod net;
pub mod queue;
pub mod runtime;
pub mod schedule;
pub mod service;
pub mod storage;
pub(crate) mod sync;
#[cfg(test)]
mod temp;
pub mod testing;
pub mod ui;
pub mod validation;

pub use crate::core::{Attr, ContextPolicy, ContextStore, Node, Page, RawHtml};
pub use crate::http::{App, Request, Response, RpcError, ServerRegistry};
pub use crate::json::Json;
pub use crate::native::rt;
pub use crate::native::rt::serve::Setup;
