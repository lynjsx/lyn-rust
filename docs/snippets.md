# Snippets

Short recipes to copy. Each is a page you can put in `ui/pages/` and open.

## Counter

```rust
// ui/pages/counter.lynrs
pub fn Counter() -> Node {
    let mut count = state(0);
    return (
        <main>
            <button onClick={|| count -= 1}>-</button>
            <b>{count}</b>
            <button onClick={|| count += 1}>+</button>
        </main>
    );
}
```

## Filter a list while typing

```rust
// ui/pages/teas.lynrs
pub fn Teas() -> Node {
    let mut query = state("");
    let teas = ["Assam", "Darjeeling", "Earl Grey", "Sencha"];
    let found: Vec<&&str> = teas.iter().filter(|t| t.to_lowercase().contains(&query.trim().to_lowercase())).collect();

    return (
        <main>
            <input type="search" value={query} onInput={|e| query = e.target.value} placeholder="Filter" />
            <ul>{found.iter().map(|t| <li key={t}>{t}</li>)}</ul>
            <p>{if found.is_empty() { "No such tea" } else { "" }}</p>
        </main>
    );
}
```

The whole list is in the page. For a long one, or one that isn't for everyone, search on the server.

## Search on the server, after a pause

```rust
// ui/pages/cities.lynrs
pub fn find_cities(q: &str) -> Vec<String> {
    let q = q.trim().to_lowercase();
    let all = ["Berlin", "Bern", "Lima", "Lisbon", "London"];
    all.iter().filter(|c| !q.is_empty() && c.to_lowercase().starts_with(&q)).take(10).map(|c| c.to_string()).collect()
}

pub fn Cities() -> Node {
    let mut q = state("");
    let mut timer = state(0);
    let mut found: Vec<String> = state(vec![]);
    let search = || found = find_cities(q);

    return (
        <main>
            <input value={q} onInput={|e| {
                q = e.target.value;
                let window = e.target.ownerDocument.defaultView;
                window.clearTimeout(timer);
                timer = window.setTimeout(search, 300);
            }} />
            <ul>{found.iter().map(|c| <li key={c}>{c}</li>)}</ul>
        </main>
    );
}
```

## Load more

```rust
// ui/pages/news.lynrs
pub fn news(after: i64) -> Vec<i64> {
    (after + 1..=45).take(20).collect()
}

pub fn News() -> Node {
    let mut items: Vec<i64> = state(news(0));
    let mut more = state(true);
    return (
        <main>
            <ol>{items.iter().map(|i| <li key={i}>News item {i}</li>)}</ol>
            <button hidden={!more} onClick={|| {
                let next = news(items.last().copied().unwrap_or(0));
                more = next.len() == 20;
                items.extend(next);
            }}>More</button>
        </main>
    );
}
```

## Pages of a list, without JavaScript

```rust
// ui/pages/archive.lynrs
pub fn Archive() -> Node {
    let page = max(1, parse_int(Page::query("page", "1")));
    let items: Vec<i64> = (1..=95).skip(((page - 1) * 10) as usize).take(10).collect();
    return (
        <main>
            <ul>{items.iter().map(|i| <li>Entry {i}</li>)}</ul>
            {if page > 1 { <a href={format!("/archive?page={}", page - 1)}>Newer</a> }}
            {if items.len() == 10 { <a href={format!("/archive?page={}", page + 1)}>Older</a> }}
        </main>
    );
}
```

## A button that waits

```rust
// ui/pages/report.lynrs
pub fn make_report() -> Result<String, String> {
    std::thread::sleep(std::time::Duration::from_millis(500));
    Ok("It has 12 pages".to_string())
}

pub fn Report() -> Node {
    let mut busy = state(false);
    let mut message = state("");
    return (
        <main>
            <button disabled={busy} onClick={|| {
                busy = true;
                message = match make_report() { Ok(m) => m, Err(e) => e };
                busy = false;
            }}>{if busy { "Making it..." } else { "Make the report" }}</button>
            <p>{message}</p>
        </main>
    );
}
```

## A message that goes away

```rust
// ui/pages/saved.lynrs
pub fn Saved() -> Node {
    let mut note = state("");
    let hide = || note = "";
    return (
        <main>
            <button onClick={|e| { note = "Saved"; e.view.setTimeout(hide, 2000); }}>Save</button>
            {if note != "" { <p role="status">{note}</p> }}
        </main>
    );
}
```

## Change first, then ask the server

```rust
// ui/pages/like.lynrs
pub fn like(on: bool) -> Result<(), String> {
    if on { Err("Please sign in to like this".into()) } else { Ok(()) }
}

pub fn Like() -> Node {
    let mut liked = state(false);
    let mut error = state("");
    return (
        <main>
            <button aria-pressed={liked} onClick={|| {
                liked = !liked;
                error = "";
                if let Err(e) = like(liked) { liked = !liked; error = e; }
            }}>{if liked { "Liked" } else { "Like" }}</button>
            <p>{error}</p>
        </main>
    );
}
```

## Dark mode, kept in the browser

```rust
// ui/pages/theme.lynrs
pub fn Theme() -> Node {
    let mut dark = state(false);
    return (
        <main class={cx("page", { "dark": dark })} onMount={|el| dark = el.ownerDocument.defaultView.localStorage.getItem("dark") == "1"}>
            <button onClick={|e| {
                dark = !dark;
                e.view.localStorage.setItem("dark", if dark { "1" } else { "0" });
            }}>{if dark { "Light" } else { "Dark" }}</button>
        </main>
    );
}
```

## Keyboard

```rust
// ui/pages/keys.lynrs
pub fn Keys() -> Node {
    let mut at = state(0);
    let rows = ["Sencha", "Assam", "Mint"];
    return (
        <ul tabindex="0" onMount={|el| el.focus()} onKeyDown={|e| {
            match e.key {
                "ArrowDown" => { e.prevent_default(); at = min(rows.len() as i64 - 1, at + 1); }
                "ArrowUp" => { e.prevent_default(); at = max(0, at - 1); }
                "Home" => at = 0,
                _ => {}
            }
        }}>
            {rows.iter().enumerate().map(|(i, r)| <li class={cx({ "on": i as i64 == at })}>{r}</li>)}
        </ul>
    );
}
```

## A file to download

```rust
// ui/pages/export.lynrs
fn csv(text: &str) -> String {
    format!("\"{}\"", text.replace('"', "\"\""))
}

#[route("GET", "/teas.csv")]
pub fn teas_csv() -> Response {
    let rows = [("Sencha", 450), ("Earl \"Grey\"", 390)];
    let mut out = String::from("name,cents\n");
    for (name, cents) in rows { out.push_str(&format!("{},{cents}\n", csv(name))); }
    let mut res = Response::bytes(200, "text/csv; charset=utf-8", out.into_bytes());
    let _ = res.set_header("Content-Disposition", "attachment; filename=\"teas.csv\"");
    res
}

#[route("GET", "/export")]
pub fn Export() -> Node {
    return (<a href="/teas.csv" download>Download the list</a>);
}
```

## More recipes in the guides

| | |
| --- | --- |
| A form with an error for each field | [Validation](endpoints.md#validation) |
| A list that is edited in place | [State](components.md#state) |
| Drag and drop | [Components](components.md#drag-and-drop) |
| A table with search, sorting and pages; a dialog; tabs | [UI Components](ui-components.md) |
| Sign in, sign out | [Auth](auth-and-middleware.md) |
| Upload pictures | [Uploads](uploads-and-storage.md) |
| A chat | [Live Updates](live.md) |
| A job with a progress bar | [Jobs](queue-and-schedule.md) |
| A cart in the header | [Shared Context](context.md) |
