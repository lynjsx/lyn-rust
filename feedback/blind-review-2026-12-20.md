# Lyn Rust — blind black-box security review (2026-12-20)

An agent with **no source access** (HTTP only, localhost) probed the five demo apps built from
`lyn-rust` v0.2.0, running in **production mode** (real `APP_SECRET`, `LYN_TRUSTED_PROXIES=127.0.0.1`,
Studio and dev auto-admin off). First security review of the Rust port. Findings were verified
against the source afterward.

## Result: framework baseline holds

The agent confirmed a wide baseline working black-box: RPC CSRF (needs `X-Lyn-Rpc:1` + json +
same-origin), HMAC-SHA256 session signatures (no `alg:none`, tamper→401), admin console + RBAC API
closed to guest/member/lead (only an admitted admin in), admin-RPC segregated from plain RPC, role
enforcement on kanban/roster (guard fires even on valid payloads), **coop guest refusal on all 18+
privileged RPCs + ledger export**, persona-switch/impersonation dead in prod, **per-account** sign-in
rate limiting, parameterized SQL, HTML/`\u003c`-escaped output, upload filename/MIME sanitized
(stored text/plain + attachment + nosniff), static traversal blocked + dotfiles hidden, no open
redirect, clean 4xx/413 on deep/oversized/bad-UTF-8/bad-type input (no 5xx/panic), and no
version/stack disclosure. Strong result for an independent port.

## Findings

| ID | Severity (deployed) | App(s) | Summary |
|----|---------------------|--------|---------|
| F-1 | Low (defense-in-depth) | framework | Session tokens default to a **shared audience** `"lyn-app"`; app isolation rests entirely on `APP_SECRET` separation |
| F-2 | Low–Medium | kanban/roster/coop demos | Sign-out clears the cookie but does not revoke the stateless token server-side (valid until 7-day expiry) |
| F-3 | Low | all demos | No `Content-Security-Policy` on app HTML (framework default; docs say add your own) |
| F-4 | Low | coop | Public `/api/v1/loan-quote` accepts negative/zero/overflow inputs, returns JSON `null` instead of a 4xx |

### F-1 — token audience is a shared constant (verified: harness artifact, real residual is defense-in-depth)
The agent's headline was "cross-app auth bypass": a token minted on kanban authenticated on coop
(whose login is disabled in production), reaching a director account + the ledger. **Root cause
check:** the test harness ran all five apps with the **same `APP_SECRET`**. `AuthManager`
(`src/auth/mod.rs`) signs tokens with `APP_SECRET` and stamps a default `aud:"lyn-app"` that is
identical for every app, and `verify_token` accepts any token whose HMAC verifies and whose audience
equals that same constant. So under a shared key, tokens cross apps and map by `sub`.

Re-tested with a **distinct** `APP_SECRET` per app (how the live demos run — per-app
`/etc/lyn-demo-*.env`): maya's kanban token on coop → **401**, ledger → **401**. So the bypass is
**not exploitable on the live site**; it requires a shared/leaked/reused secret.

Residual real issue (Low, defense-in-depth): the framework offers no app-binding beyond the key —
`audience` defaults to a non-unique `"lyn-app"`. Suggested hardening: default the audience to
something app-specific (e.g. derived from the app name/dir or a key-id from `APP_SECRET`), or require
it be set, so a shared key alone does not grant cross-app impersonation. The mechanism already exists
(`AuthManager.audience` is settable) — only the default is weak.

### F-2 — sign-out does not revoke the token
The demos use their own `Session` wrapper over `AuthManager::new` (stateless signed tokens,
in-memory revocation store) and `sign_out` only sets the cookie to a dead value; it never calls
`revocations.revoke(jti)`. A token captured before logout replays successfully until `exp` (7 days).
The framework *has* revocation (`verify_token` checks `is_revoked`) and the DB-session path
(`open_auth` + `AuthManager::sign_out`) does invalidate — the demos just don't use it. Fix: revoke
the presented token's `jti` on sign-out (needs a db-backed revocation store / `open_auth`), or
shorten token TTL.

### F-3 — no CSP by default
Documented (`docs/security.md`: "There is no Content-Security-Policy by default. Add one…"). Demos
could opt into a `script-src 'self' 'unsafe-inline'` policy via `SecurityHeaders` in setup.

### F-4 — coop loan-quote input validation
`/api/v1/loan-quote?principal=1e308&term=…` returns 200 with `null` (NaN/Inf) fields; negatives give
zeros. App-level: validate ranges and reject non-finite with a 4xx.

## Not pursued (unconfirmed leads, see agent report)
Roster payroll-export IDOR (no reachable job_id to test ownership scoping); whether cross-app writes
are performable under F-1's shared-key scenario (no destructive writes run); taskboard cookie name.

Method: brief `lyn-scratch/blind-rust/agent/BRIEF.md`, full agent report + curl reproducers
`.../agent/report.md`.

## Fixes applied (PR, branch security-fixes-blind-review)
- F-1: each demo's `Session::new` now sets `tokens.audience = <cookie name>` (per-app), so a token
  signed for another app on a shared/leaked `APP_SECRET` is refused on the audience check (verified:
  with one shared secret, kanban's token → coop now 401; login still 200).
- F-2: `Session::sign_out(req)` verifies the presented token and revokes its `jti`; replay after
  sign-out → 401 (in-memory revocation, per process).
- F-3: a default `Content-Security-Policy` (`script-src 'self' 'unsafe-inline'` for inline islands)
  is set via `SecurityHeaders` in taskboard/kanban/roster/coop setups.
- F-4: `/api/v1/loan-quote` and the `loans_quote` RPC validate principal (1–100,000,000, finite) and
  term (1–600) and return 400 instead of `null` fields.
All apps `check --full` clean; `cargo test` green; each fix reproduced. No framework code changed
(the token-audience default `"lyn-app"` is unchanged; the demos now set a per-app value — a framework
follow-up could make that default app-specific).
