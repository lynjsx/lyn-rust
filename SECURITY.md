# Security Policy

## Reporting a vulnerability

Please do not open a public issue for security problems.

Report vulnerabilities privately through GitHub's private vulnerability reporting:
open https://github.com/lynjsx/lyn-rust/security/advisories/new (or the **Security** tab of
the repository, then **Report a vulnerability**).

Include the affected version or commit, a description of the problem, and steps or a
proof of concept to reproduce it. We aim to acknowledge reports within 5 working days,
and to agree a disclosure date with you once a fix is ready.

## Supported versions

Security fixes are made on the latest release line only.

| Version | Supported |
|---------|-----------|
| 0.3.x   | Yes       |

## Scope

This policy covers the `lyn-rust` crate (`src/`, the `lynrs` CLI), the browser runtime in `runtime/`,
and the DevTools extension in `devtools/`. Editor plugins are in [lynjsx/lyn-editors](https://github.com/lynjsx/lyn-editors). The apps in `examples/`
are demos: report problems in them too, but they are not supported releases.

In development, Lyn Studio, the Admin Console of an app with nothing to sign in with, and the Console's sign-in with one click are open to
a browser on the same computer. What connects from there for others and says so in a header (tunnels, proxies) is refused. A raw TCP
forward (`ssh -R`, `ngrok tcp`), or a proxy that passes on no address, can't be told from the developer: that isn't a vulnerability.
[docs/studio.md](docs/studio.md#who-can-open-it) says how to set up a proxy.

Security-relevant defaults and verification against the common Lyn hardening baseline (H-01..H-35) are
documented in `feedback/hardening-baseline.md`.
