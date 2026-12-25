# Rust in the Browser

Event handlers, values computed from state, and markup that changes run in the browser as JavaScript. Lyn translates a part of Rust for that, with Rust's
meaning: `7 / 2` is 3, `{:.2}` rounds as in Rust, an index out of bounds is an error. Anything else is the compile error `LYNRS012` at its line, so
nothing breaks silently.

Code that reads no state, and isn't in a handler, stays on the server and can be any Rust. When the browser can't run something, the answer is
usually to move it there: into a `let` that reads no state, or into a [server function](components.md#server-functions).

```rust
// ui/pages/cart.lynrs
#[derive(Clone, PartialEq)]
pub struct Line {
    pub name: String,
    pub price: f64,
    pub count: i64,
}

pub fn Cart() -> Node {
    let mut lines: Vec<Line> = state(vec![
        Line { name: "Sencha".into(), price: 4.5, count: 1 },
        Line { name: "Mug".into(), price: 12.0, count: 2 },
    ]);
    let mut find = state("");

    // These follow state, so the browser computes them again
    let total: f64 = lines.iter().map(|l| l.price * l.count as f64).sum();
    let shown: Vec<&Line> = lines.iter().filter(|l| l.name.to_lowercase().contains(&find.to_lowercase())).collect();
    let size = match lines.iter().map(|l| l.count).sum::<i64>() { 0 => "empty", 1..=3 => "small", _ => "large" };

    return (
        <main>
            <input value={find} onInput={|e| find = e.target.value} />
            <ul>{shown.iter().enumerate().map(|(i, l)| <li key={l.name}>{i + 1}. {l.name} x {l.count}</li>)}</ul>
            <p id="total">{format!("Total: {total:.2}, {size}")}</p>
            <button id="more" onClick={|| for l in lines.iter_mut() { l.count += 1; }}>One more of each</button>
            <button id="clear" onClick={|| if confirm("Empty the cart?") { lines.clear(); }}>Empty</button>
        </main>
    );
}
```

## What works

**Statements**: `let` with patterns, `if`, `if let`, `let ... else`, `match` with guards, `for`, `while`, `loop`, `break`, `continue`, `return`, and local closures.

**Values**: numbers, strings, `bool`, `char`, tuples, arrays, ranges with both ends, `vec![]`, `format!`, structs and plain enums of `.lynrs` files,
`Some`, `None`, `Ok`, `Err`, `as`, `matches!`.

| Type | Methods |
| --- | --- |
| Strings | `len`, `is_empty`, `trim`, `trim_start`, `trim_end`, `to_uppercase`, `to_lowercase`, `to_ascii_uppercase`, `to_ascii_lowercase`, `contains`, `starts_with`, `ends_with`, `replace`, `repeat`, `split`, `split_whitespace`, `lines`, `chars`, `eq_ignore_ascii_case`, `parse::<i64>()`, `parse::<f64>()` |
| Numbers | `abs`, `min`, `max`, `clamp`, `pow`, `powi`, `powf`, `signum`, `abs_diff`, `saturating_sub`, `saturating_add`, `rem_euclid`, `div_ceil`, `is_positive`, `is_negative`; of an `f64` also `floor`, `ceil`, `round`, `trunc`, `sqrt`, `is_nan` |
| Lists and iterators | `iter`, `map`, `filter`, `filter_map`, `flat_map`, `flatten`, `enumerate`, `zip`, `chain`, `rev`, `take`, `skip`, `step_by`, `any`, `all`, `find`, `position`, `fold`, `count`, `len`, `is_empty`, `sum`, `product`, `min`, `max`, `first`, `last`, `next`, `nth`, `get`, `contains`, `join`, `concat`, `collect` |
| `Option` | `unwrap`, `expect`, `unwrap_or`, `unwrap_or_else`, `unwrap_or_default`, `map`, `map_or`, `and_then`, `filter`, `or`, `or_else`, `is_some`, `is_none`, `is_some_and`, `is_none_or` |
| `Result` | `is_ok`, `is_err`, `ok`, `unwrap`, `expect`, `unwrap_or`, `unwrap_or_default` |
| Maps with `String` keys | `get`, `contains_key`, `len`, `is_empty`, `keys`, `values`, `iter` |
| `Json` | `["key"]`, `[0]`, `get`, then `as_str`, `as_i64`, `as_f64`, `as_bool`, `as_array`, `is_null`. Better: declare a struct with the fields you need |
| All | `clone`, `to_string`, `to_owned` |

These change a value in a handler:

| On | |
| --- | --- |
| A list | `push`, `pop`, `insert`, `remove`, `retain`, `clear`, `truncate`, `extend`, `reverse`, `sort`. They are statements: `let last = items.pop();` doesn't work |
| A string | `push`, `push_str`, `clear` |
| A map | `insert`, `remove` |
| Anything | `=`, `+=`, `-=`, `*=`, `/=`, `%=`, also on a field or an item: `rows[0].done = true` |

## Functions

| | |
| --- | --- |
| `max(a, b)`, `min(a, b)`, `len(x)` | |
| `map(list, \|x\| ...)`, `filter(list, \|x\| ...)` | Give a `Vec` |
| `parse_int(text)`, `parse_float(text)` | The number in a text, or 0 |
| `number_format(1234.5, 2)` | `1,234.50` |
| `ucfirst(text)`, `url_encode(text)` | |
| `cx("tab", { "on": open })` | [Classes by condition](components.md#markup) |
| `is_allowed("tasks.edit")` | [Permissions](auth-and-middleware.md#permissions) |
| `Page::path()`, `Page::query("q", "")` | The address |

Only in handlers:

| | |
| --- | --- |
| a function of yours | Runs [on the server](components.md#server-functions) |
| `navigate("/orders")` | Opens a page: [Navigation](pages.md#navigation) |
| `Page::redirect("/login")` | The same, without a history entry, and only to pages of this site |
| `load_page("/orders")` | Opens a page as a link with `data-reload` does: the layout is rendered again |
| `push_url("/orders?tab=open")`, `replace_url(...)` | Changes the address and leaves the page as it is, with or without a history entry |
| `alert("...")`, `confirm("...")` | The browser's dialogs |
| `println!("{n}")` | Writes to the browser's console |

## The event

A handler's parameter is the browser's event, `|e|` or `|e: Event|`. It has the fields and methods that [browsers give it](https://developer.mozilla.org/docs/Web/API/Event), by
their names there. Lyn knows the types of a few; compute with others only after `as i64` or `as f64`:

| | |
| --- | --- |
| `e.target.value` | Text, also of `<input type="number">`: `n = parse_int(e.target.value)` |
| `e.target.checked` | `bool` |
| `e.key`, `e.shiftKey`, `e.ctrlKey`, `e.metaKey`, `e.altKey` | Of the keyboard |
| `e.prevent_default()`, `e.stop_propagation()` | Or by their own names, `e.preventDefault()` |

The rest of the browser is there as `window` and `document`, by the names it has in JavaScript:

```rust
// ui/pages/notes.lynrs
pub fn Notes() -> Node {
    let mut text = state("");
    let mut seconds = state(0);
    return (
        <main>
            <textarea value={text}
                      onMount={|| {
                          let saved = window.localStorage.getItem("draft");
                          if saved != None { text = saved; }
                          window.setInterval(|| seconds += 1, 1000);
                      }}
                      onInput={|e| text = e.target.value}></textarea>
            <button onClick={|| { window.localStorage.setItem("draft", text); }}>Keep in this browser</button>
            <button onClick={|| { window.navigator.clipboard.writeText(text); }}>Copy</button>
            <p>Open for {seconds} seconds</p>
        </main>
    );
}
```

Nothing checks these names, so a misspelled one fails in the browser. Fields can follow each other, but a method can't be called on what another one gave:
`e.target.closest("form").reset()` is an error, and `e.target.form.reset()` works. A timer like this goes on after the visitor goes to another page of the app
[in place](pages.md#navigation).

## Differences from Rust

- **Numbers** are the browser's: exact up to 2^53. An `i32` or `u8` doesn't overflow at the end of its type, except where you cast (`n as u8`). There is no
  `f32`.
- **Casts** give what Rust gives: `300 as u8` is 44, `-1.5 as u8` is 0, and `n as usize` of a negative number is far beyond any list, as a number that isn't exact (it is past
  2^53). An enum has no `as i32` in the browser: write a `match`.
- **Ownership and borrowing** aren't checked in handlers, and `*` and `&` change nothing. Two states can hold the same list without `clone`; changing one
  leaves the other as it is.
- **Types** of what a handler does are checked only where Lyn knows them: ``  `n` is a whole number, and this is a string: parse_int(...) reads one ``.
- **Strings** have no byte positions: `&text[0..3]` is an error. Use `text.chars().take(3).collect::<String>()`.

## When you see LYNRS012

| Message | Do |
| --- | --- |
| `load() runs on the server, and what it is given here depends on state` | Call it in the handler and keep the result in a state |
| `the browser can't run .split_once() ...`, `the browser can't run std::time::SystemTime::now()` | Compute it on the server |
| `the compiler doesn't know the type of what .trim() is called on` | Declare it: `let name: String = ...` |
| `the compiler can't tell whether / is of whole numbers` | Write `as i64` or `as f64` after one of them |
| `say what to collect into` | `.collect::<Vec<_>>()` or `.collect::<String>()` |
| `say what to add up` | `.sum::<i64>()`, or declare the local's type |
| ``the browser can't run `?`: use match or if let`` | Look at the result with `match` |
| `a server function can't be called for each item inside an expression` | Use a `for` loop in the handler |
| `the browser doesn't know X: declare the struct in a source file` | Types from `.rs` files stay on the server |

## Debugging

`lynrs compile ui/pages/cart.lynrs` shows the JavaScript made of a file. In the browser, an error in a handler is in the console with the component's
name: `[Lyn] <Cart> click handler failed: ...`. The extension in the repository's `devtools` folder adds a panel to Chrome's developer tools with each
component's state, which you can change there.
