# Security

What Lyn Rust does by itself, and what you must do.

## Check these first

1. Set `APP_ENV=production` and an `APP_KEY` of at least 32 bytes wherever others can reach the app, test sites included.
2. Write `s.user(...)` in the [setup file](getting-started.md#the-setup-file). Without it, `#[auth]` and `#[permission]` know one user only: whoever the admin console lets in.
3. Put `#[auth]` or `#[permission]` on every server function, endpoint and page that isn't for everyone. A function that a handler calls is open by default, also when its page is protected.
4. In the function, check that the record belongs to the user: a guard doesn't know which record is asked for.
5. Return `RpcError`, or a `String` that you wrote for the visitor. The text of a SQL error as a `String` is shown to everyone.
6. Keep secrets out of states, and out of markup and handlers: [what the page has](components.md#what-the-visitors-page-has).
7. Behind a proxy, set [`LYN_TRUSTED_PROXIES`](building-and-deploying.md#https-and-the-proxy), or rate limits count all visitors as one.

## Output

- Text and attributes are escaped. `html={...}`, `Node::raw(...)` and a text given to `Page::head(...)` aren't: they are for HTML you trust. Give `Page::head` markup instead, as in `Page::head(<meta name="description" content={about} />)`.
- URL attributes with a scheme other than `http`, `https`, `mailto`, `tel`, `sms` or `blob` become `about:blank`; images may also use `data:image/...`.
- `srcdoc={...}` and `onclick={...}` are compile errors, and neither is ever written from data.
- A value that only another visitor's branch would show isn't in the page. Where the server can't decide that, compiling fails (`LYNRS014`).

## Requests

| | |
| --- | --- |
| Server functions | Only those that a handler calls. Only `POST` with `Content-Type: application/json` and `X-Lyn-Rpc: 1`, from the same origin. At most 1 MB, 64 levels of JSON, 100 calls in a batch. Arguments are checked against their types, and more of them than the function has are refused |
| Endpoints | `POST`, `PUT`, `PATCH` and `DELETE` from other sites are refused: [Requests from other sites](endpoints.md#requests-from-other-sites). At most 10 MB, 1000 parts and 100 files in a form |
| Redirects | `Page::redirect` and `Response::redirect` stay on the site. The address goes out in ASCII, percent-encoded |
| Headers and cookies | Line breaks in names or values are an error. A header put into `Response::headers` directly with one isn't sent |
| Static files | Only files really inside `public/`, also through links. Names that start with a dot are hidden, except `.well-known` |
| Connections | 512 at a time; the next ones get a 503 or wait. 15 seconds for all headers (64 KB) and 15 for the body, plus one for each 4 KB of it that came; a slower request gets a 408 or no answer. A line among them that isn't a header, a second `Host` or `Content-Length`, and headers that end too early are refused |

There is no token in forms: the origin of a request decides. A browser always sends it with a `POST`.

## Response headers

Set on every response that doesn't have them already:

| Header | Value |
| --- | --- |
| `X-Frame-Options` | `SAMEORIGIN` |
| `X-Content-Type-Options` | `nosniff` |
| `Referrer-Policy` | `strict-origin-when-cross-origin` |
| `Cross-Origin-Opener-Policy` | `same-origin` |
| `Permissions-Policy` | `camera=(), microphone=(), geolocation=()` |
| `Strict-Transport-Security` | Over HTTPS, as a trusted proxy says: one year, with subdomains |

There is no `Content-Security-Policy` by default. Add one, and change others, in the setup file. An empty value leaves a header out:

```rust
// in setup()
use lyn::http::SecurityHeaders;

let headers = SecurityHeaders::default()
    .with_override("Content-Security-Policy", "default-src 'self'; script-src 'self' 'unsafe-inline'; style-src 'self' 'unsafe-inline'; img-src 'self' data: blob:; object-src 'none'; base-uri 'self'")
    .with_override("Permissions-Policy", "");
s.app.with_security_headers(headers);
```

Pages need `'unsafe-inline'` for scripts: a component's code is in the page, and there is no option for a nonce.

## Secrets

`APP_KEY` signs sessions, tokens and links to files, in the code that you give it to. `lynrs new` makes one; `openssl rand -hex 32` another. In production the app doesn't start without one of 32 bytes or more.
A new secret signs everyone out. Keep `.env` out of version control, as `lynrs new` sets it up, and out of `public/`.

Passwords are kept as PBKDF2-HMAC-SHA256 with 600,000 rounds. `lyn::crypto` has `random_hex(32)` for your own keys, `ct_eq(a, b)` to compare them in constant time, and `hmac_sha256_hex(key, message)`.

## Other services

| | |
| --- | --- |
| [HTTPS](endpoints.md#calling-other-services), [mail](mail.md#smtp), [S3](uploads-and-storage.md#s3), [Redis](cache.md#redis), [OAuth](auth-and-middleware.md#oauth) | Over TLS 1.2 or newer, by the system's library. The certificate and the host in it are checked, and nothing can turn that off |
| Passwords and keys | For mail and the mail services, OAuth and SMTP, they are refused over plain connections to other computers. `redis://` isn't: use `rediss://` |
| Addresses that visitors give | `OutboundClient::new().public_only()` connects to public addresses only, whatever a name leads to |

## Development tools

[Studio](studio.md) and `/_lyn/hmr` exist only outside production. They answer this computer only, refuse unknown host names (which stops DNS rebinding), proxies and requests from other sites, and are outside
your middleware, so a CORS rule can't open them. The [admin console](admin.md) without a password is the same in development, and closed in production. A request that comes through a tunnel or a proxy is a visitor elsewhere, unless every address in its headers
is this computer's: any header whose name ends like an address header counts (`X-Forwarded-For`, `X-Real-IP`, `CF-Connecting-IP`, `Fly-Client-IP`, ...), and one that can't be read does too. [What passes on no address](studio.md#who-can-open-it) can't be told
from you.

The message of an error, with its file and line, is for the same browsers only, with the passwords and keys of `.env` and of addresses such as `redis://user:secret@host` hidden. Everybody else reads that something went wrong.

Studio keeps the last [mails](studio.md#what-is-kept-for-these-pages) in `.lyn-cache/studio`, for your user alone, and only while it is in use. Don't copy `.lyn-cache` to a server: `lynrs build` makes what goes there.

A [demo](studio.md#components-of-others) of the Online Explorer is somebody else's code. The system keeps it from your files and from the network, or it doesn't run.

## Reporting a problem

See [SECURITY.md](../SECURITY.md). `feedback/hardening-baseline.md` in the repository lists the checks that the tests cover.
