# Hardening Baseline: Lyn-Rust (`.lynrs`)

Verification of Lyn-Rust against the common Lyn hardening baseline (H-01 to H-35) shared across all Lyn ports.

**Totals:** 35 Met, 0 Gap, 0 N/A.

| # | Item | Implementation | Verified By |
|---|---|---|---|
| H-01 | Dev tools: off in prod, loopback, Host check, same-site, no proxy, no CORS | `App::handle` serves Studio & HMR before global middleware/CORS, disables in prod, gates via `security::dev_request_refusal` | `tests/hardening_baseline.rs` (`h01_dev_tools_gating`) |
| H-02 | Explicit production detection; no debug output | `Env::is_production()` (`LYN_ENV` then `APP_ENV` == `production`/`prod`), `ServerRegistry::is_debug()`, `render_dev_error_page()` | `h02_h03_production_and_secrets` |
| H-03 | No default secret; >= 32 bytes in production | `Env::check_secret`, `security::require_secret`, `AuthManager::new`, `OAuthClient::new`, `LocalDisk::new`, `ServiceAuth::new`, `build_project_app` | `h02_h03_production_and_secrets` |
| H-04 | Health endpoints don't leak versions | `/_lyn/health` & `/api/health` return `{ok, status}` only; `Response::set_header` strips `X-Powered-By` | `h04_h05_health_and_security_headers` |
| H-05 | Default security headers, overridable | `SecurityHeaders::default()` (`nosniff`, `SAMEORIGIN`, `Referrer-Policy`, `COOP: same-origin`, `Permissions-Policy`, HTTPS-only HSTS) on every `App` response | `h04_h05_health_and_security_headers` |
| H-06 | Body size, JSON depth, multipart count limits, 413 | Server rejects oversized `Content-Length` before buffering; `MAX_JSON_DEPTH = 64`; `MAX_MULTIPART_PARTS = 1000`, `MAX_MULTIPART_FILES = 100`, `MAX_RPC_BATCH = 100` | `h06_body_depth_multipart_limits` |
| H-07 | CSRF on state-changing requests | RPC requires JSON + `X-Lyn-Rpc: 1` + same-origin; App rejects cross-site unsafe endpoints; Admin & Studio require header + same-origin | `h07_csrf_protection` |
| H-08 | No CR/LF/NUL in headers | `Response::set_header`, `set_cookie`, `Page::redirect`, `OutboundClient::send`, `Message::validate`, length-prefixed RESP2 | `h08_h09_headers_and_redirects` |
| H-09 | No open redirects | `Response::redirect` & `Page::redirect` local-only; Router rejects `//host` & absolute-form; compiled `Page::redirect` passes `sameOrigin: true` | `h08_h09_headers_and_redirects` |
| H-10 | Static files: traversal, dotfiles, symlinks | `sanitize_static_rel_path` blocks `..`, `%2e`, `\`, dotfiles (except `.well-known`); `path_within_root` blocks escaping symlinks | `h10_static_files_hardening` |
| H-11 | Session cookies | `HttpOnly`, `SameSite=Lax`, `Secure` in prod/HTTPS, 8h TTL, rotated ID/CSRF on login & privilege change, server-side logout invalidation | `h11_h12_sessions_and_trusted_proxies` |
| H-12 | Client IP only from trusted proxies | `client_ip_from_forwarded` right-to-left only from `trusted_proxies`; Studio uses raw socket peer; Mesh verifies IP in signed token | `h11_h12_sessions_and_trusted_proxies` |
| H-13 | Guards fail closed everywhere | `AuthManager::can`, `Permissions::check`, `ServerRegistry` fail closed without guard, Admin per-item ability fails closed | `h13_h14_guards_and_ratelimit` |
| H-14 | Rate limiting on, trusted IP, bounded memory | `RateLimiter` bounded (`MAX_MEMORY_BUCKETS = 10_000`) with expired-then-oldest eviction + `0700`/`0600` file store | `h13_h14_guards_and_ratelimit` |
| H-15 | Passwords | PBKDF2-HMAC-SHA256 600,000 default rounds, bounded upper limit, constant-time compare, dummy hash for unknown users, rehash on login | `h15_h16_h17_passwords_crypto_tokens` |
| H-16 | Constant-time compares & CSPRNG | `crypto::ct_eq` (SHA-256 + `black_box` XOR), OS `/dev/urandom` CSPRNG only | `h15_h16_h17_passwords_crypto_tokens` |
| H-17 | Tokens carry purpose and expiry | `lyn-auth`, `lyn-oauth-state`, `lyn-storage-url`, `lyn-service` distinct purposes + expiry + revocation | `h15_h16_h17_passwords_crypto_tokens` |
| H-18 | Service mesh signatures, window, replay | `ServiceAuth` binds target/caller/method/path/body SHA-256, 60s TTL, default-ON single-use `ReplayCache`, fresh token per retry | `h18_h19_h20_mesh_live_oauth` |
| H-19 | Live channels default-deny | `LiveHub` deny-by-default, 400 on missing channels, max 32 channels, rechecked every poll, `Queue::job_guard()` checks owner | `h18_h19_h20_mesh_live_oauth` |
| H-20 | OAuth verified emails & bound state | `OAuthClient` PKCE S256, signed HttpOnly cookie, 10m TTL, single-use nonce, only `email_verified == true` accepted | `h18_h19_h20_mesh_live_oauth` |
| H-21 | Mass assignment closed | `ModelRepo` `guarded = ["*"]` by default, trimmed case-folded guard/fillable checks | `h21_h22_h23_h24_data_and_rpc` |
| H-22 | SQL identifiers & values | `validate_ident` (`^[A-Za-z_][A-Za-z0-9_]*$`), dialect quoting, `validate_op` allowlist, NUL rejection, bound params, savepoint tx | `h21_h22_h23_h24_data_and_rpc` |
| H-23 | Validation numeric rules & unknown rules | `validate()` compares numeric value for `integer`/`numeric`, unknown rule fails closed with 422 | `h21_h22_h23_h24_data_and_rpc` |
| H-24 | RPC typed args & no extras | `ServerRegistry` validates arity, types, and rejects unknown named / extra positional args | `h21_h22_h23_h24_data_and_rpc` |
| H-25 | URL attributes, `srcdoc`, `on*`, `navigate()` | `safe_url(url, attr)` incl. `srcset` & `data:image/` image-only; `LYNRS005`/`LYNRS006` compile errors; SSR & `lyn.js` parity | `h25_h26_h27_output_and_runtime` |
| H-26 | Prototype pollution | `runtime/lyn.js` own-key proxy guards `__proto__`/`constructor`/`prototype` | `tests/runtime_test.mjs` |
| H-27 | Embedded JSON escaping & bad UTF-8 | `Json::to_script_json()` escapes `<`, `>`, `&`, `'`, U+2028, U+2029; `sanitize_utf8` replaces invalid UTF-8 with U+FFFD | `h25_h26_h27_output_and_runtime` |
| H-28 | SMTP smuggling & TLS | `smtp_data_section()` normalizes CR/LF before dot-stuffing; refuses plaintext AUTH to non-loopback; CRLF rejected in headers | `h28_h29_h30_h31_mail_upload_storage_outbound` |
| H-29 | Upload names & sniffed extensions | `UploadedFile::safe_name()` strips paths/control/leading dots; `safe_extension()` derived strictly from magic-byte `sniff_mime()` | `h28_h29_h30_h31_mail_upload_storage_outbound` |
| H-30 | Storage paths, perms, expiring URLs | `LocalDisk` blocks traversal & symlink escapes, `0700`/`0600` modes, signed expiring URLs; `LogTransport` & `TokenRevocations` `0700`/`0600` | `h28_h29_h30_h31_mail_upload_storage_outbound` |
| H-31 | Outbound HTTP | `OutboundClient` timeouts, no redirect following, header validation, per-segment S3 encoding, refuses HTTPS downgrade | `h28_h29_h30_h31_mail_upload_storage_outbound` |
| H-32 | `SECURITY.md` | Present at repo root with private GitHub reporting & scope | Verified on disk |
| H-33 | `.github/dependabot.yml` | Weekly updates for `cargo`, `npm`, and `github-actions` | Verified on disk |
| H-34 | `.gitignore` | Ignores `.env`, `.env.*`, `*.pem`, `*.key`, `*.db`, `*.sqlite`, `/storage/`, `/target/`, `.lyn-cache/` | Verified on disk |
| H-35 | Dependency audit | Zero external Cargo runtime dependencies (`[dependencies]` empty in `Cargo.toml`); `terser` dev-only for `runtime/build.mjs` | Verified via `Cargo.toml` |
