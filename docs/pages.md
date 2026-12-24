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
| `ui/pages/docs/[...path].lynrs` | `/docs/{path*}`: one segment or more |
| `ui/pages/order_history.lynrs` | `/order-history` |
| `ui/pages/layout.lynrs` | Around every page: the [layout](#the-layout) |
| `ui/pages/admin/layout.lynrs` | Around the pages in `admin`, inside the one above |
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

`{path*}` at the end takes one segment or more: `/docs/{path*}` gets `guide/start` for `/docs/guide/start`. Segments like `..` are a 404.

A fixed path comes before one with a parameter: `/products/new` is that page and not the product "new", whatever the order of the files and the code.

## Parameters

The parts of the URL fill the parameters of the component, by name. A value that doesn't fit the type is a 404: `/products/mug` for an `id: i64`.

| | |
| --- | --- |
| `slug: &str`, `id: i64` | A part of the URL. Another name is the error `LYNRS016`, ``  `tab` isn't in the page's address ``, so a visitor can't set a parameter you didn't mean |
| `req: &Request` | The [request](endpoints.md#the-request), with cookies and headers |
| `Page::query("tab", "info")`, `Page::query("page", 1)`, `Page::query("all", false)` | A value after the `?`, as the second one is: a text, a number or a `bool`. The second when there is none, or it doesn't fit |
| `Page::path()` | The path, such as `/products/7` |

Text parameters are decoded: in `/tags/green%20tea`, `name` is `green tea`. They can have any characters, also a `/` that was sent as `%2F`, so check
one before you make the name of a file from it.

## The Page functions

| Call | Does |
| --- | --- |
| `Page::title("Orders")` | Sets `<title>`. Follows state when the text uses it |
| `Page::head(<link rel="icon" href="/icon.png" />)` | Adds markup to `<head>`. Given a text, it adds that as it is: never put in what someone typed |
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

A folder can have a layout too. It goes around the pages in that folder, inside the layout above:

```rust
// ui/pages/admin/layout.lynrs
pub fn AdminLayout(children: Node) -> Node {
    Page::title("Administration");
    return (<div class="admin"><aside><a href="/admin/orders">Orders</a></aside><section>{children}</section></div>);
}
```

Give its function a name of its own: browsers know layouts by them, and keep those that two pages share. **A layout guards nothing**: put `#[auth]` on the pages.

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
| `"mpa"` | Loads the page, as on any website |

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

`navigate` adds an entry to the history; `Page::redirect` replaces the current one, and goes to pages of this site only. `load_page` loads the page from the start, with the layout, and `push_url` and `replace_url` change only the address. Forms (`<form method="post">`)
always load the page they lead to.

## Errors in a page

A panic while a page renders is a 500, and so is an `Err` of the page that isn't for the visitor. The terminal names the file and the line, also when the statement is in a component:

```text
thread '<unnamed>' panicked at ui/pages/order.lynrs:12:
index out of bounds: the len is 0 but the index is 0
```

With `lynrs serve`, the page shows the same with the lines around it, to a browser on this computer only, and without the passwords and keys of `.env`. Visitors elsewhere, such as a phone on your network or
through a tunnel, read that something went wrong, and in production `500 Internal Server Error`. The log is the same. `RUST_BACKTRACE=1` adds the calls that led there.

## Common mistakes

| What you see | Cause |
| --- | --- |
| `GET /about is already About in ui/pages/about.lynrs` | Two pages with one URL |
| `Layout is also the layout in ui/pages/layout.lynrs` | Two layouts with one name: call this one `AdminLayout` or the like |
| The menu still shows the old user after signing in | The layout isn't rendered again after a `navigate`. Use `load_page`, a form, or a link with `data-reload` |
| `` `tab` isn't in the page's address `` | A parameter of a page is a part of its URL only. Use `Page::query` |
| `Page::redirect("https://...") leaves this site: give a path (/...)` | For another site, use an [endpoint](endpoints.md#responses) with `Response::redirect_external` |
