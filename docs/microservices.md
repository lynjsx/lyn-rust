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

## Try it

```bash
lynrs serve --split --replicas 2
# [lynrs] split: reports=http://127.0.0.1:8081,http://127.0.0.1:8082
# Lyn-Rust (development) on http://127.0.0.1:8080
```

This starts the app, and two processes for each service on the ports after the app's. They end with `lynrs`, and one that stops by itself is started again.

## On a server

`lynrs split:plan --replicas 2` proposes the ports. Start the [built program](building-and-deploying.md) once for each process:

```bash
lynrs build
export INTERNAL_SERVICE_KEY=…        # from: lynrs service:keygen
LYN_SERVICE=reports ./dist/app --port 8081 &
LYN_SERVICE=reports ./dist/app --port 8082 &
LYN_SPLIT_SERVICES="reports=http://127.0.0.1:8081,http://127.0.0.1:8082" ./dist/app --port 8080
```

| Variable | |
| --- | --- |
| `LYN_SERVICE` | This process is that service. Without it, it is the app that visitors reach |
| `LYN_SPLIT_SERVICES` | Where the services are: `name=address,address;name=address`. One that isn't named runs in the app itself |
| `INTERNAL_SERVICE_KEY` | The same everywhere, at least 32 bytes. A split app doesn't start without it |

The variables can be in `.env` too. **Over `http://`, others on the network can read the calls**: use it on one computer or a private network, and `https://` addresses elsewhere.

## What happens in a call

- The browser calls the app. The app checks the guards (`#[auth]`, `#[permission]`, `#[rate_limit]`, `#[middleware]`), then passes the call on, to the copies in turn. When one can't be reached, the next one gets it.
- The call carries a token for this one request: for this service, path and body, valid for a minute, and once only. The copies of a service in one folder share what they have seen, in `.lyn-cache/service-calls`.
- A service answers signed calls of its own functions, and `/_lyn/health`. Everything else is a 401: pages, files, Studio, the Admin Console, and calls with a visitor's cookie.
- The function gets its arguments, `req.user_id` and `req.visitor()`, but no cookies and no headers. So it can't sign anyone in, and `req.context()` gives what a visitor without cookies has.
- An error of the function reaches the visitor as usual. When no copy answers, it is `This part of the site doesn't answer right now. Please try again`, with status 502; the
  addresses and the reason are in the app's output. A refusal that isn't Lyn's own (no JSON in it, as from a proxy in between) counts as no answer. When the function may have run all the same, it is `This part of the site didn't answer. Please check whether it was done before you try again`.

**A call runs once.** Another copy gets it when the first couldn't be reached or had no room for it. When a copy fails while it works on the call, or doesn't answer within ten seconds, the function may have run, so the call ends with an error.
For functions that may run twice, such as those that only read, say so in the setup file, and the next copy tries:

```rust
// in setup()
s.safe_to_repeat(&["yearly_total"]);
```

Only calls from a browser are passed on. Where your Rust calls the function, as when a page renders, it runs in the same process.

With `s.open_db()`, all processes use the same database file, and [live updates](live.md#several-processes) reach every page whichever process publishes them.

## An app that does this in its setup

An app made for version 0.1.1 has a `Mesh` in its setup file. It goes on working: after `s.app.rpc.set_service_forwarder(...)`, Lyn leaves the variables to your code. Better remove that code, as the above replaces it; then the guards run in the app and no longer in the service.

## Common mistakes

| What you see | Cause |
| --- | --- |
| `no function has #[service("report")], which LYN_SERVICE names` | A name is misspelled, or no browser code calls the function |
| `a split app signs its calls with INTERNAL_SERVICE_KEY, which is missing` | Set it for every process |
| `INTERNAL_SERVICE_KEY: Weak secret: expected at least 32 bytes, got 8` | It is too short |
| `This process answers signed calls only` | Someone asked the service itself, or the keys of the two differ |
| `port 8081 is taken: the processes of --split use the ports after the app's` | Choose another `--port` |
