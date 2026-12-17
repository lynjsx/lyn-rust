# Microservices

Some server functions can run in another process: a service that needs much memory, or one that you want to restart by itself. The app stays one program. Each process is told which part it is, and
calls between them are signed.

Start with one process. Split when you have a reason: each call between services costs a request, and what is [in memory](building-and-deploying.md#one-process) isn't shared.

## Mark the functions

```rust
// ui/actions/reports.lynrs
#[service("reports")]
#[auth]
pub fn yearly_total(year: i64, req: &Request) -> Result<String, String> {
    if year > 2026 { return Err("That year isn't over".into()); }
    Ok(format!("{year}: 1250 (process {}, for user {})", std::process::id(), req.user_id.as_deref().unwrap_or("?")))
}
```

```rust
// ui/pages/index.lynrs
pub fn Index() -> Node {
    let mut total = state("");
    return (
        <main>
            <button onClick={|| total = match yearly_total(2026) { Ok(t) => t, Err(e) => e }}>Total</button>
            <p>{total}</p>
        </main>
    );
}
```

`#[service]` alone changes nothing: the function runs where it is called.

## Split in the setup file

```rust
// setup.rs
use std::sync::Arc;
use lyn::http::Response;
use lyn::service::{Mesh, ServiceAuth, SERVICE_TOKEN_HEADER};
use lyn::Setup;

fn signed_in(req: &lyn::Request) -> Option<String> {
    req.cookie("who").map(str::to_string) // your own check: see the Auth guide
}

fn split(s: &mut Setup) -> Result<(), String> {
    let nodes = s.env.get_or("LYN_SPLIT_SERVICES", "");
    let me = s.env.get("LYN_SERVICE");
    if nodes.is_empty() && me.is_none() {
        return Ok(()); // one process
    }
    let key = s.env.get("INTERNAL_SERVICE_KEY").ok_or("INTERNAL_SERVICE_KEY is missing")?;

    // Calls of another service's functions go there
    let mut mesh = Mesh::new(me.clone().unwrap_or_else(|| "gateway".into()), &key)?;
    mesh.load_split_env(&nodes);
    mesh.safe_to_repeat(&["yearly_total"]); // functions that only read: see below
    s.app.rpc.set_service_forwarder(me.clone(), Arc::new(move |service, name, args, req| mesh.forward_rpc(service, name, args, req)));

    let Some(me) = me else { return Ok(()) }; // the gateway
    // A service: only signed calls come in
    let auth = ServiceAuth::new(&key)?;
    s.app.pipeline.push("signed", Arc::new(move |req, next| {
        let token = req.header(SERVICE_TOKEN_HEADER).unwrap_or("").to_string();
        match auth.verify(&token, &me, &req.method, &req.path, &req.body) {
            Ok(call) => {
                req.user_id = call.user_id;
                req.visitor_ip = call.client_ip;
                next(req)
            }
            Err(e) => Response::text(401, e),
        }
    }));
    Ok(())
}

pub fn setup(s: &mut Setup) -> Result<(), String> {
    s.user(signed_in);
    split(s)
}
```

Keep the order: middleware that you add before `split` sees unsigned requests too.

## Run it

`lynrs split:plan` proposes ports, one for each copy of each service:

```bash
lynrs split:plan --replicas 2
# Gateway: http://127.0.0.1:8080
# LYN_SPLIT_SERVICES="reports=http://127.0.0.1:8081,http://127.0.0.1:8082"
#   LYN_SERVICE=reports lynrs serve . --port 8081
#   LYN_SERVICE=reports lynrs serve . --port 8082
```

Use the [built program](building-and-deploying.md) instead of `lynrs serve`, which can't run twice in one folder:

```bash
lynrs build
export INTERNAL_SERVICE_KEY=…        # from: lynrs service:keygen
export LYN_SPLIT_SERVICES="reports=http://127.0.0.1:8081,http://127.0.0.1:8082"
LYN_SERVICE=reports ./dist/app --port 8081 &
LYN_SERVICE=reports ./dist/app --port 8082 &
./dist/app --port 8080
```

| Variable | |
| --- | --- |
| `LYN_SPLIT_SERVICES` | `name=address,address;name=address`. Plain `http://` only |
| `LYN_SERVICE` | Which service this process is. Without it, it is the gateway |
| `INTERNAL_SERVICE_KEY` | The same everywhere, at least 32 bytes |

Only the setup code above reads these variables. Visitors reach the gateway only; let the services listen on a private address.

## What happens in a call

- The browser calls the gateway. The function has `#[service("reports")]`, so the gateway passes the call on, to the copies in turn. When one can't be reached, the next one gets it.
- The call carries a token for this one request: for this service, path and body, valid for a minute, and once only. A copy of it is refused: `Replayed service token rejected (H-18)`.
- The guards (`#[auth]`, `#[permission]`, `#[rate_limit]`) run in the service. It gets the id that `s.user` gives in the gateway, as `req.user_id`, and the visitor's address; no cookies or headers. Roles must be known there too: give them in
  the same setup file, or keep them in a shared database.
- An error of the function reaches the visitor as usual. When no copy answers, it is `This part of the site doesn't answer right now. Please try again`, with status 502; the
  addresses and the reason are in the gateway's output. When the function may have run all the same, it is `This part of the site didn't answer. Please check whether it was done before you try again`.
- A call that goes around in a circle ends after 8 steps with a 508.

**A call runs once.** Another copy gets it when the first couldn't be reached or had no room for it. When a copy fails while it works on the call, or doesn't answer within ten seconds, the function may have run, so the call ends with an error.
For functions that may run twice, such as those that only read, `mesh.safe_to_repeat(&["yearly_total"])` has the next copy try.

Only calls from a browser are passed on. Where your Rust calls the function, as when a page renders, it runs in the same process.

## Common mistakes

| What you see | Cause |
| --- | --- |
| `LYN_SPLIT_SERVICES has no addresses for service 'reports'` in the output | The name isn't in the variable |
| `Weak secret: expected at least 32 bytes, got 8` | `INTERNAL_SERVICE_KEY` is too short |
| `Malformed service token` | Someone asked the service itself, without the gateway |
