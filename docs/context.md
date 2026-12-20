# Shared Context

`context("name", first)` is a [state](components.md#state) that all components on the page share. Use it when one component changes a value that
another shows: a cart in the header, a chosen language, an open side panel.

```rust
// ui/components/cart.lynrs
pub fn AddToCart(sku: &str) -> Node {
    let mut cart: Vec<String> = context("cart", vec![]);
    return (<button class="add" onClick={|| cart.push(sku.to_string())}>Add {sku}</button>);
}

pub fn CartBadge() -> Node {
    let mut cart: Vec<String> = context("cart", vec![]);
    return (<b id="badge">{cart.len()} in your cart</b>);
}
```

```rust
// ui/pages/layout.lynrs
pub fn Layout(children: Node) -> Node {
    return (<div><header><CartBadge /></header>{children}</div>);
}
```

```rust
// ui/pages/index.lynrs
pub fn Index() -> Node {
    return (<main><AddToCart sku="mug" /><AddToCart sku="sencha" /></main>);
}
```

A component's props can't follow its parent's state, so this is also the way for a component inside another one to follow it.

## How it works

- The name is a text in quotes, the same in every component that shares the value. Give it the same type and the same first value everywhere; nothing
  checks that.
- It obeys the rules of `state()`: in a `let mut` at the top of the component, changed in handlers, read anywhere in the component. The body of the
  component can't change it, as it can a `state()`.
- It lives as long as the page is open, also when the visitor goes to other pages of the app [in place](pages.md#navigation). A reload starts over with the
  first value, and so does every other tab.
- The first value comes from the server. When a page opened in place brings another one, the value the browser has stays.

## The first value from the setup file

```rust
// setup.rs
use lyn::Setup;

pub fn setup(s: &mut Setup) -> Result<(), String> {
    s.context("theme", |req| req.cookie("theme").unwrap_or("light").to_string());
    s.server_context("plan", |req| if req.user_id.is_some() { "pro" } else { "free" });
    Ok(())
}
```

```rust
// ui/components/theme.lynrs
pub fn ThemePicker() -> Node {
    let mut theme: String = context("theme");
    return (<button class={theme} onClick={|| theme = if theme == "dark" { "light" } else { "dark" }}>{theme}</button>);
}

pub fn export(req: &Request) -> Result<String, RpcError> {
    let plan: String = req.context("plan")?;
    if plan == "pro" { Ok("Here it is".into()) } else { Err(RpcError::new(402, "That needs the pro plan")) }
}

pub fn ExportButton() -> Node {
    let mut said = state("");
    return (<button onClick={|| match export() { Ok(t) => said = t, Err(e) => said = e }}>Export {said}</button>);
}
```

With a name alone, `context` starts with what the setup gives for this visitor; write the type, as the name doesn't say it. Each is asked once for a page, so all components show the same.

| In the setup | `context("name")` in a component | `req.context::<T>("name")` on the server |
| --- | --- | --- |
| `s.context(name, \|req\| ...)` | Yes, and so in the page's source | Yes |
| `s.server_context(name, \|req\| ...)` | An error: the page fails | Yes |

## A first value in the component

Or load it in a function that every component with this context calls:

```rust
// ui/components/currency.lynrs
fn currency(req: &Request) -> String {
    req.cookie("currency").unwrap_or("EUR").to_string()
}

pub fn set_currency(code: &str) -> Result<(), String> {
    if !["EUR", "USD"].contains(&code) { return Err("We don't have that one".into()); }
    lyn::http::set_rpc_cookie("currency", code, Some(365 * 86400));
    Ok(())
}

pub fn CurrencyPicker(req: &Request) -> Node {
    let mut code = context("currency", currency(req));
    return (
        <select value={code} onChange={|e| { code = e.target.value; set_currency(code); }}>
            <option>EUR</option>
            <option>USD</option>
        </select>
    );
}

pub fn Price(cents: i64, req: &Request) -> Node {
    let mut code = context("currency", currency(req));
    return (<span class="price">{number_format(cents as f64 / 100.0, 2)} {code}</span>);
}
```

```rust
// ui/pages/shop.lynrs
pub fn Shop(req: &Request) -> Node {
    return (<main><CurrencyPicker req={req} /><Price cents={1250} req={req} /></main>);
}
```

`set_rpc_cookie` keeps the choice for the next visit: it adds a cookie to the answer of a server function
([Cookies](auth-and-middleware.md#cookies)).

## Keep server data on the server

A context that a component uses is in the page's source, like a state. Don't put more in it than the visitor may see, and don't trust what comes back: the
visitor can change it. A price or a total is the server's to compute when the order comes in.

## Common mistakes

| What you see | Cause |
| --- | --- |
| `context() must be at the top of the component, outside if, for and match` | It stands in a branch. Move it up |
| `write context("name", first value)` | The name isn't a text in quotes, or a value is missing |
| One component changes, another doesn't | The names differ, or one of them has `state()` |
| The old value is there after signing in as someone else | The page was opened in place. Use a form or `data-reload`, which start over |
