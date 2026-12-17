# Pages, Layouts and Navigation

A file in `ui/pages` is a page. Its place and name give the URL:

```rust
// ui/pages/about.lynrs
pub fn About() -> Node {
    Page::title("About us");
    return (<main><h1>About us</h1></main>);
}
```

| File | URL |
| --- | --- |
| `ui/pages/index.lynrs` | `/` |
| `ui/pages/about.lynrs` | `/about` |
| `ui/pages/blog/index.lynrs` | `/blog` |
| `ui/pages/blog/[slug].lynrs` | `/blog/{slug}`: any one segment |
| `ui/pages/order_history.lynrs` | `/order-history` |
| `ui/pages/layout.lynrs` | Around every page: the [layout](#the-layout) |
| `ui/pages/not_found.lynrs` | The [404 page](#not-found) |

The URL is in small letters, with dashes for underscores. `/about/` gives the same page as `/about`; `/About` is a 404.

When a file has several components, the page is the one named like the file (`OrderHistory` in `order_history.lynrs`, `Index` in `index.lynrs`). If
there is none, that is the error `LYNRS010`, `which of Row, Total is the page?`. `lynrs list` shows what each URL leads to.

## Choosing the URL yourself

`#[route]` on a component gives it a URL, in any folder. In a file that has one, only the components with a `#[route]` are pages:

```rust
// ui/pages/products.lynrs
#[route("GET", "/products")]
pub fn Products() -> Node {
    return (<ul><li><a href="/products/7">Mug</a></li></ul>);
}

#[route("GET", "/products/{id}")]
pub fn Product(id: i64, req: &Request) -> Node {
    let tab = Page::query("tab", "info");
    return (<main><h1>Product {id}</h1><p>{tab} {req.header("accept-language")}</p></main>);
}
```

There is no pattern for several segments.

**The first page that fits wins**, in the order of the file names and then of the code. `/products/new` in a file of its own after `/products/{id}`, or
`ui/pages/blog/new.lynrs` beside `ui/pages/blog/[slug].lynrs`, is never reached. Put such pages in one file, with the fixed URL first.

## Parameters

The parts of the URL fill the parameters of the component, by name. A value that doesn't fit the type is a 404: `/products/mug` for an `id: i64`.

| | |
| --- | --- |
| `slug: &str`, `id: i64` | A part of the URL. Another name is the error `LYNRS016`, ``  `tab` isn't in the page's address ``, so a visitor can't set a parameter you didn't mean |
| `req: &Request` | The [request](endpoints.md#the-request), with cookies and headers |
| `Page::query("tab", "info")` | A value after the `?`, or the second text. Always a `String` |
| `Page::path()` | The path, such as `/products/7` |

Text parameters come as they are in the URL, with `%20` for a space. Decode them when they can have more than letters, digits and dashes:

```rust
// ui/pages/tags.lynrs
use lyn::http::security::percent_decode;

#[route("GET", "/tags/{name}")]
pub fn Tag(name: &str) -> Node {
    let name = percent_decode(name).unwrap_or_default();
    return (<h1>{name}</h1>);
}
```

## The Page functions

| Call | Does |
| --- | --- |
| `Page::title("Orders")` | Sets `<title>`. Follows state when the text uses it |
| `Page::head("<link rel=\"icon\" href=\"/icon.png\">")` | Adds HTML to `<head>`, as it is: never put in what someone typed |
| `Page::redirect("/login")` | Answers with a redirect (302) to a page of this app, whatever the component returns. Another site is an error: give a path |
| `Page::path()`, `Page::query("q", "")` | The address |

```rust
// ui/pages/mailbox.lynrs
pub fn Mailbox() -> Node {
    let mut unread = state(3);
    Page::title(format!("Mailbox ({unread})"));
    return (<button onClick={|| unread = max(0, unread - 1)}>Read one</button>);
}
```

A page without a title has `APP_NAME` from `.env`, or else `Lyn`. The first of `public/site.css`, `public/style.css` and `public/app.css` that exists is
linked by itself, and so is `public/favicon.svg`, unless the page or the layout adds a stylesheet or an icon with `Page::head`.

## When there is nothing to show

A page can return a `Result`. `RpcError::not_found` shows the 404 page:

```rust
// ui/pages/orders.lynrs
fn order(id: i64) -> Option<String> {
    ["Green tea", "Mug"].get(id as usize).map(|s| s.to_string())
}

#[route("GET", "/orders/{id}")]
pub fn OrderPage(id: i64) -> Result<Node, RpcError> {
    let item = order(id).ok_or_else(|| RpcError::not_found("no such order"))?;
    Page::title(format!("Order {id}"));
    Ok(<main><h1>Order {id}</h1><OrderNote item={item} /></main>)
}

pub fn OrderNote(item: &str) -> Node {
    let mut note = state("");
    return (<p>{item}: <input value={note} onInput={|e| note = e.target.value} /> {note}</p>);
}
```

Another status, as in `RpcError::new(410, "Gone")`, shows its text on a bare page. The errors that pages and server functions can return are the
[same](components.md#errors).

A component with state can't return a `Result` (`LYNRS014`). Load the data in the page and give it to a component, as above.

## The layout

`ui/pages/layout.lynrs` goes around every page, which it gets as `children`:

```rust
// ui/pages/layout.lynrs
pub fn Layout(children: Node) -> Node {
    Page::title("Tea shop");
    let mut open = state(false);

    return (
        <div class="site">
            <nav>
                <button onClick={|| open = !open}>{if open { "Close" } else { "Menu" }}</button>
                <a href="/">Home</a>
                <a href="/about">About</a>
            </nav>
            <main>{children}</main>
        </div>
    );
}
```

- A title of the page wins over the layout's.
- The layout can take `req: &Request` too, and no other parameters.
- It can have state, but `children` must stay where they are: markup around them that changes with state is an error.

**There is one layout.** A second `layout.lynrs` in a folder below doesn't go inside the first: one of the two is used, for all pages. For a part of
the site with a frame of its own, write a component with `children: Node` and put it around the content of those pages.

## Not found

`ui/pages/not_found.lynrs` is shown with status 404, inside the layout, for an unknown URL and after `RpcError::not_found`:

```rust
// ui/pages/not_found.lynrs
pub fn NotFound() -> Node {
    Page::title("Not found");
    return (<section><h1>Nothing here</h1><p>There is no page at {Page::path()}</p></section>);
}
```

Without one the answer is the text `Not Found`.

## Navigation

Links are plain links: `<a href="/about">`. What a click does depends on `navigation` in `lyn.json`:

| Value | A click on a link within the app |
| --- | --- |
| `"spa"` (the default) | Fetches the page and swaps what is inside the layout. The layout keeps its state |
| `"ssr"` | Loads the page, as on any website |

The server renders the page either way, with the same guards. With `"spa"`:

- A link is fetched ahead when the pointer rests on it. Put `data-no-prefetch` on a link that changes something when followed, or better, make it a
  form with a button. Links to `/logout`, `/sign-out` and the like are never fetched ahead.
- `data-reload` on a link makes it a normal page load. So do `target`, `download` and `rel="external"`. Use it for links after which the layout should be
  rendered again.
- The link to the current page gets `aria-current="page"`, and `<html>` has `data-lyn-loading` while a page is on its way.
- A page without any interactive part, also in the layout, has no scripts in production, and links on it load pages normally.

From a handler:

```rust
// ui/pages/checkout.lynrs
pub fn pay(amount: i64) -> Result<i64, String> {
    if amount <= 0 { Err("Nothing to pay".into()) } else { Ok(1) }
}

pub fn Checkout() -> Node {
    let mut error = state("");
    return (
        <main>
            <button onClick={|| navigate("/about")}>About us</button>
            <button onClick={|| match pay(450) {
                Ok(id) => Page::redirect(format!("/orders/{id}")),
                Err(e) => error = e,
            }}>Pay</button>
            <p>{error}</p>
        </main>
    );
}
```

`navigate` adds an entry to the history; `Page::redirect` replaces the current one, and goes to pages of this site only. Forms (`<form method="post">`)
always load the page they lead to.

## Errors in a page

A panic while a page renders is a 500. `lynrs serve` shows its message, and the terminal its place:

```text
thread '<unnamed>' panicked at src/file3.rs:12:17:
index out of bounds: the len is 0 but the index is 0
[lyn] OrderPage panicked: index out of bounds: the len is 0 but the index is 0
```

Line 12 is line 12 of the `.lynrs` file. Which file `file3` is stands at the top of `.lyn-cache/app/src/main.rs`. In production visitors see
`500 Internal Server Error`; the log is the same.

## Common mistakes

| What you see | Cause |
| --- | --- |
| A page shows another one's content | Another pattern came first. See [Choosing the URL yourself](#choosing-the-url-yourself) |
| `GET /about is already About in ui/pages/about.lynrs` | Two pages with one URL |
| The menu still shows the old user after signing in | The layout isn't rendered again after a `navigate`. Sign in with a form, or link with `data-reload` |
| `` `tab` isn't in the page's address `` | A parameter of a page is a part of its URL only. Use `Page::query` |
| `Page::redirect("https://...") leaves this site: give a path (/...)` | For another site, use an [endpoint](endpoints.md#responses) with `Response::redirect_external` |
