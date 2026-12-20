# Components

A component is a function in a `.lynrs` file whose name starts with a capital and that returns `Node`. It returns markup, in parentheses:

```rust
// ui/components/counter.lynrs
pub fn Counter(start: i64, label: Option<&str>) -> Node {
    let mut count = state(start);
    let doubled = count * 2;

    return (
        <section class="counter">
            <p>{label.unwrap_or("Count")}: {count}, doubled: {doubled}</p>
            <button onClick={|| count += 1}>Add one</button>
        </section>
    );
}
```

```rust
// ui/pages/index.lynrs
pub fn Index() -> Node {
    return (
        <main>
            <Counter start={5} />
            <Counter start={10} label="Other" />
        </main>
    );
}
```

`pub` components can be used in every `.lynrs` file, without a `use`. Functions that start with a small letter are
[server functions](#server-functions) and helpers. Everything outside the markup is Rust, compiled as it is.

## Markup

| Write | For |
| --- | --- |
| `<p>{name}</p>` | A value: text, a number, a `char`, `Node`, or an `Option` or `Vec` of these. Text is escaped. `None`, `true` and `false` show nothing |
| `<img src={url} alt="Photo" />` | Attributes: a Rust expression in braces, or a string in quotes. For a text with values in it: `title={format!("Hi {name}")}` |
| `<>...</>` | Several elements without one around them |
| `<input disabled />` | An attribute that is `true`. One that is `false` or `None` is left out |
| `class={cx("tab", { "on": open })}` | Classes by condition. `cx` takes strings, `Option`s and `{ "name": condition }` |
| `style={{ "width": format!("{}px", w) }}` | Inline styles |
| `{if open { <p>Open</p> }}` | Markup by condition, with or without an `else`; `match` works too |
| `{rows.iter().map(\|r\| <li key={r.id}>{r.name}</li>)}` | A list. `key` lets the browser move a row instead of rewriting it |
| `<select value={chosen}>`, `<textarea value={text}></textarea>` | Follow state like `<input value={...}>`: [see below](#select-and-textarea) |
| `{/* note */}` | A comment, left out of the page |
| `className`, `htmlFor` | Accepted as `class` and `for` |

Tags must be closed. Mistakes are reported with their place:

```text
ui/pages/index.lynrs:5:19: [LYNRS001] error: expected </p>, found </b>
ui/pages/index.lynrs:6:9: [LYNRS013] error: there is no component <Cuonter>: a component is a function with a capital letter that returns Node
```

A value that isn't one of these, such as a struct, is an error of `rustc`: `` `Row` can't be shown in markup ``. Use one of its fields.

A URL attribute (`href`, `src`, `action`, ...) with a scheme like `javascript:` is written as `about:blank`.

### Select and textarea

Both follow state with `value={...}`, like an `<input>`. The page arrives with the right option and text, also without JavaScript:

```rust
// ui/pages/settings.lynrs
pub fn Settings() -> Node {
    let mut size = state("m");
    let mut about = state("Likes tea");
    return (
        <form>
            <select value={size} onChange={|e| size = e.target.value}>
                <option value="s">Small</option>
                <option value="m">Medium</option>
            </select>
            <textarea value={about} onInput={|e| about = e.target.value}></textarea>
        </form>
    );
}
```

For a `<select multiple>`, put `selected={...}` on each option instead.

### Trusted HTML

`html={...}` puts HTML in an element as it is. Only use it for HTML you made or sanitized yourself. The element can't have children as well
(`LYNRS002`).

```rust
// ui/components/article.lynrs
pub fn ArticleBody(rendered: &str) -> Node {
    return (<div class="article" html={rendered} />);
}
```

## Props

The parameters of a component are its attributes, matched by name:

- They are types of Rust, and `rustc` checks them. For text, take `&str`: a `String` and a `&str` can both be given.
- Every one must be given, except those of type `Option`, which are `None` when left out. A missing one is the error ``<Counter> needs `start` ``. An `Option<i64>` can be
  given an `i64` as well as an `Option`.
- `children: Node` is what stands between the tags. Other parameters can be `Node` too: `footer={<b>Bye</b>}`.

```rust
// ui/components/card.lynrs
pub fn Card(title: &str, footer: Option<Node>, children: Node) -> Node {
    return (
        <section class="card">
            <h2>{title}</h2>
            {children}
            {footer.map(|f| <footer>{f}</footer>)}
        </section>
    );
}
```

```rust
// ui/pages/about.lynrs
pub fn About() -> Node {
    return (<Card title="About us" footer={<b>Since 1999</b>}><p>We sell tea.</p></Card>);
}
```

**Components are rendered by the server, so their props can't follow the parent's state.** `<Badge n={count} />` with a state `count` is the error
`LYNRS013`, and so is an event handler given to a component. Put the state and the markup that follows it in one component, or share the
state with [`context()`](context.md).

A function that returns `Node` and starts with a small letter is a helper for markup: `{price_tag(450)}`.

## Static and interactive

A component without `state()`, `context()`, `live()`, `call()` and event handlers is **static**: the server renders it, and the browser gets no
code for it. Any other component is an **island**: the page carries its state, the code of its handlers, and the values that code reads.
What exactly is in the page is in [What the visitor's page has](#what-the-visitors-page-has).

## State

```rust
// ui/pages/todo.lynrs
#[derive(Clone, PartialEq)]
pub struct Todo {
    pub id: usize,
    pub title: String,
    pub done: bool,
}

pub fn TodoPage() -> Node {
    let mut draft = state(String::new());
    let mut items: Vec<Todo> = state(vec![Todo { id: 1, title: "Buy tea".into(), done: false }]);
    let open = items.iter().filter(|t| !t.done).count();

    return (
        <main>
            <form onSubmit={|e| {
                e.prevent_default();
                if draft.trim().is_empty() { return; }
                items.push(Todo { id: items.len() + 1, title: draft.trim().to_string(), done: false });
                draft = String::new();
            }}>
                <input value={draft} onInput={|e| draft = e.target.value} />
                <button>Add</button>
            </form>
            <p>Open: {open}</p>
            <ul>
                {items.iter().map(|t| (
                    <li key={t.id}>
                        <label>
                            <input type="checkbox" checked={t.done} onChange={|| {
                                items = items.iter().map(|x| if x.id == t.id { Todo { done: !x.done, ..x.clone() } } else { x.clone() }).collect::<Vec<_>>();
                            }} />
                            {t.title}
                        </label>
                        <button onClick={|| items.retain(|x| x.id != t.id)}>Delete</button>
                    </li>
                ))}
            </ul>
        </main>
    );
}
```

- `state(first)` stands in a `let mut` at the top of the component, outside `if` and loops (`LYNRS003`). The server renders the page with the first
  value, and the browser goes on from there.
- A state holds numbers, `bool`, strings, `char`, `Option`, `Vec`, maps with `String` keys, tuples of two or three, `Json`, and structs and enums of
  `.lynrs` files made of these. An enum must have plain variants (`High`, not `High(3)`). Another type is an error of `rustc`:
  `` `Instant` can't be sent to the browser ``.
- Write the type when the first value doesn't say it: `let mut open: Option<i64> = state(None);`.
- It changes in event handlers, by `=`, `+=` and the like, by a method that changes it (`push`, `retain`, `clear`, ...), or by a field
  (`row.done = true`).
- **Derived values**: a local computed from state (`open` above) is computed again in the browser when the state changes, and so is the markup. It must be
  code the browser can run: see [Rust in the Browser](browser-stdlib.md).
- A `state()` variable that the body of the component changes is a derived value too, and handlers can't change it:
  [Conditions](#conditions-if).

Two components of the same kind have a state each. To share one, use [`context()`](context.md).

## Conditions: `if`

An `if` that reads state works the way it reads. Locals computed from state are computed again in the browser, with the values they get in branches
and loops, and so is the markup the component returns, with its handlers:

```rust
// ui/pages/inbox.lynrs
#[derive(Clone)]
pub struct Message {
    pub id: i64,
    pub subject: String,
}

fn messages() -> Vec<Message> {
    vec![Message { id: 1, subject: "Welcome".into() }, Message { id: 2, subject: "Your order".into() }]
}

pub fn Inbox() -> Node {
    let mut unread = state(12);
    let mut open: Option<i64> = state(None);
    let messages = messages();

    let mut label = "No messages";
    if unread > 9 { label = "Lots of messages"; } else if unread > 0 { label = "A few messages"; }

    if let Some(id) = open {
        return (<article><button onClick={|| open = None}>Back</button><p>Message {id}</p></article>);
    }
    return (
        <section>
            <h2>{label}</h2>
            <button onClick={|| unread = 0}>Mark as read</button>
            <ul>{messages.iter().map(|m| <li key={m.id} onClick={|| open = Some(m.id)}>{m.subject}</li>)}</ul>
        </section>
    );
}
```

A value that the body chooses may be declared with `state()`, to show who reads the code that it changes on the page:

```rust
// ui/pages/level.lynrs
pub fn Level() -> Node {
    let mut count = state(0);
    let mut level = state("low");
    if count > 2 { level = "high"; } else { level = "low"; }
    return (<button onClick={|| count += 1}>{count}: {level}</button>);
}
```

`level` follows `count`. It works like `let mut level = "low";`: if nothing it reads is state, the server computes it once. Change a variable in
one place, in the body or in handlers: the body would overwrite what a handler gave it, so both together are an error (`LYNRS012`). Let
handlers change one variable, and compute a second one from it. Variables of `context()`, `live()` and `call()` change in handlers only.

`if`/`else`, `if let`, `let ... else`, `match`, `for`, `while`, early returns, an `if` or `match` at the end, markup in a local, and `Page::title()` in a
branch all follow state. A condition that reads no state is the server's: it is decided once, with any Rust in it.

What the browser can't follow or run is an error at its line, never a page that stays as it was:

| Code that depends on state | Write instead |
| --- | --- |
| A function of yours on a value that changes: `let rows = search(&query);` (`LYNRS012`) | Call it in the event handler and keep the result in a state |
| A method or a `std` function the browser doesn't have (`LYNRS012`) | Compute it on the server: in a `let` that reads no state, or in a server function |
| `return` in a loop, or a local changed one field at a time (`LYNRS014`) | Find what you look for first, then choose with `if`; give a local whole values with `=` |
| A component tag in markup that is rendered again, or given a value that changes (`LYNRS013`) | Keep the tag where it always is and put the `if` inside the component, or write its markup there |
| `7 / n` where the type isn't known, `{:?}`, `.collect()` without a type (`LYNRS012`) | Declare the type; use `{}` |

### What the visitor's page has

Everything in a page's source can be read by the one who gets it. A value that only one branch shows is left out when the server's conditions close
that branch for this visitor: not only in `if is_admin { ... }` and after `if !is_admin { return ...; }`, but also with state in the same condition
(`if open && is_admin`, in either order) and through locals that hold such conditions. Where the server can't work a condition out, because it depends on an
item of a list or on a closure, that is the error `LYNRS014`: compute it in a `let` of its own.

What a page does have:

- the first value of each `state()`, `context()` and `live()` that something the visitor can come to reads, whole;
- of the server's values, what browser code reads: of a row in a list the fields it reads, but of every row. A row that is kept in a state, compared or
  given to a server function is sent whole. A list whose rows are chosen by state is sent whole: choose on the server what a visitor may not have;
- the answers to the server's conditions, `true` or `false`, and the parts of arithmetic with state: `if limit * n > 3 { note }` sends `limit` and `note` to
  everyone;
- the code of every handler and every branch, with the text and the literals in it, for everyone. Don't write a secret in markup.

A condition hides; it doesn't protect. Check permissions again in the server functions that handlers call.

A server value that only a branch on state shows, as in `{if open { day(created) } else { String::new() }}`, is computed when the page is rendered, whether
the branch is open or not.

## Events

An attribute `on` + a capital, such as `onClick`, `onInput`, `onSubmit`, `onKeyDown` or `onDrop`, takes a closure. It gets the browser's event, if it
asks for it:

```rust
// ui/pages/events.lynrs
pub fn Events() -> Node {
    let mut text = state("");
    let mut log = state("");
    let clear = || { text = ""; log = "cleared"; };

    return (
        <main>
            <input value={text}
                   onInput={|e| text = e.target.value}
                   onKeyDown={|e| if e.key == "Escape" { text = ""; }} />
            <button onClick={|| text = "x"}>One statement</button>
            <button onClick={|| { text = text.to_uppercase(); log = "done"; }}>Several</button>
            <button onClick={clear}>A local closure</button>
            <p>{log}</p>
        </main>
    );
}
```

Handlers exist only as JavaScript. They can use the part of Rust in [Rust in the Browser](browser-stdlib.md); the rest is a compile error. The types of what
they do are checked where Lyn knows them, and not by `rustc`, which never sees them. So a `&str` can be given to a state that began as a `String`, and
ownership doesn't matter.

`onclick={...}` in small letters is the error `LYNRS006`. `onDoubleClick` is the browser's `dblclick`.

The event has the browser's fields (`e.target.value`, `e.target.checked`, `e.key`, `e.shiftKey`, `e.clientX`), and `e.prevent_default()` and
`e.stop_propagation()`. More in [Rust in the Browser](browser-stdlib.md#the-event).

### onMount

`onMount` runs once, with the element, when the page is ready:

```rust
// ui/pages/find.lynrs
pub fn Find() -> Node {
    let mut ready = state(false);
    return (
        <main onMount={|| ready = true}>
            <input placeholder="Search" onMount={|el| el.focus()} />
            <p>{if ready { "The page reacts now" } else { "Loading" }}</p>
        </main>
    );
}
```

## Server functions

A handler that calls a function of a `.lynrs` file calls it on the server:

```rust
// ui/pages/subscribe.lynrs
pub fn subscribe(email: &str) -> Result<String, String> {
    if !email.contains('@') { return Err("That is no email address".into()); }
    if email == "taken@example.com" { return Err("Already subscribed".into()); }
    Ok(format!("Subscribed {email}"))
}

pub fn Subscribe() -> Node {
    let mut email = state("");
    let mut message = state("");
    let mut error = state("");
    let mut busy = state(false);

    return (
        <form onSubmit={|e| {
            e.prevent_default();
            busy = true;
            error = "";
            match subscribe(email) {
                Ok(m) => message = m,
                Err(e) => error = e,
            }
            busy = false;
        }}>
            <input value={email} onInput={|e| email = e.target.value} />
            <button disabled={busy}>Subscribe</button>
            <p class="ok">{message}</p>
            <p class="error">{error}</p>
        </form>
    );
}
```

- The call waits for the answer; the next line runs after it.
- Parameters and results are the types that [a state can hold](#state). `&str`, `&[T]` and `Option<&str>` are fine as parameters. Others are the error
  `LYNRS016`. What the browser sends is checked: `save("x")` for an `i64` is refused with 422, `id must be a whole number`.
- A parameter `req: &Request` gets the request, and isn't given in the call: `pub fn mine(req: &Request, n: i64)` is called as `mine(3)`.
- It may live in any `.lynrs` file of the app, and can be called by your Rust as well. It can't be `async` or generic.
- A function that only the server's code calls can't be called from outside.

**Every function that a handler calls can be called by anyone** who can reach the app, with any arguments. Check the user and the input: see
[Auth](auth-and-middleware.md#protecting-functions-endpoints-and-pages).

### Errors

| The function | The visitor gets |
| --- | --- |
| returns `Err(String)` or `Err("...")` | Your text, with status 422 |
| returns `Err(RpcError::new(409, "Already taken"))` | Your text and status. Also `RpcError::not_found`, `forbidden`, `unauthorized`, `bad_request` |
| returns another error: `Box<dyn std::error::Error>`, `std::io::Error`, `ParseIntError`, `ParseFloatError`; or `?` gave it a database's error | `Internal Server Error`; the error itself is in the server's output |
| panics | The same |

In development the last two show the real message.

In a handler, `match save(x) { Ok(v) => ..., Err(e) => ... }` and `if let Err(e) = save(x)` look at the result; `e` is the text. Without them, `total =
save(x)` gets the value itself, also when the function returns a `Result`: after an error the handler stops, and the browser's console says why. Use `match` for every
call whose failure the visitor should see. On a function that returns something else it is the error `LYNRS012`, so give a `Result` to a function with
[a guard](auth-and-middleware.md#protecting-functions-endpoints-and-pages) too. `?` doesn't work in handlers.

A server that can't be reached is an `Err` too: `Could not reach the server to call subscribe()`.

## Requests: `call()`

`call()` makes a request and keeps what became of it in values that the markup follows. It is for your [endpoints](endpoints.md), other addresses, uploads, and calls that need a "loading" of their own:

```rust
// ui/pages/search.lynrs
#[derive(Clone)]
pub struct Hit { pub id: i64, pub name: String }

pub struct NewHit { pub name: String }

#[route("GET", "/api/hits")]
pub fn api_hits(q: &str) -> Vec<Hit> {
    let all = [Hit { id: 1, name: "Sencha".into() }, Hit { id: 2, name: "Genmaicha".into() }];
    all.into_iter().filter(|h| h.name.to_lowercase().contains(&q.to_lowercase())).collect()
}

#[route("POST", "/api/hits")]
pub fn api_new_hit(name: String) -> Result<Response, RpcError> {
    if name.is_empty() { return Err(RpcError::new(422, "A name, please")); }
    Ok(Response::json(201, &Json::from(name)))
}

#[route("GET", "/search")]
pub fn Search() -> Node {
    let mut q = state("");
    let (hits, _, error, loading, search, ..) = call::<Vec<Hit>>(get(format!("/api/hits?q={}", url_encode(q))).initial(vec![]));
    let (added, status, problem, _, add, ..) = call::<String>(post("/api/hits").header("X-From", "search"));
    return (
        <main>
            <input value={q} onInput={|e| { q = e.target.value; search(); }} />
            <p>{if loading { "Searching" } else { "" }} {error}</p>
            <ul>{hits.iter().map(|h| <li key={h.id}>{h.name}</li>)}</ul>
            <button onClick={|| { add(NewHit { name: q }); }}>Add</button>
            <p id="added">{status}: {added.unwrap_or("".to_string())} {problem}</p>
        </main>
    );
}
```

It gives eight values. Name those you need, write `_` for one between them, and end with `..`:

| | |
| --- | --- |
| data | What came back, of the type in `call::<...>`. An `Option`, or the type itself with `.initial(value)` |
| status | `"idle"`, `"loading"`, `"success"` or `"error"` |
| error | `Option` with the message |
| loading | `bool` |
| run | Starts the request, in a handler. It gives the data, or `None` after an error |
| progress | How much of an upload is sent, 0 to 100 |
| error data | `Option<Json>`: what an `RpcError` had with it, such as the fields of a [validation](endpoints.md#validation) |
| code | The HTTP status, or 0 |

- What it calls is `get(url)`, `post(url)`, `put(url)`, `patch(url)`, `delete(url)`, or a closure: `call(|n: i64| half(n))` for a server function.
- A `get` starts when the page is there, and so does a closure without parameters. The others wait for `run`. `.lazy()` has a `get` wait too.
- `run(value)` sends a value as JSON, or a file: `run(file)` in `onChange={|e| if let Some(file) = e.target.files.first() { run(file); }}` sends it as a form with the field `file`. `.body(value)` gives a body that is always the same.
- A new `run` drops the request before it, so an old answer never replaces a newer one. So does leaving the page.
- The URL can read state, and is read when the request starts. Another site must allow requests from yours (CORS).

## Drag and drop

The browser's drag events work as they are:

```rust
// ui/pages/sort.lynrs
pub fn Sort() -> Node {
    let mut items: Vec<String> = state(vec!["One".into(), "Two".into(), "Three".into()]);
    let mut dragged = state(String::new());

    return (
        <ul>
            {items.iter().map(|item| (
                <li key={item} draggable="true"
                    onDragStart={|| dragged = item.clone()}
                    onDragOver={|e| e.prevent_default()}
                    onDrop={|e| {
                        e.prevent_default();
                        if dragged == *item { return; }
                        items.retain(|x| *x != dragged);
                        let at = items.iter().position(|x| x == item).unwrap_or(0);
                        items.insert(at, dragged.clone());
                    }}>
                    {item}
                </li>
            ))}
        </ul>
    );
}
```

## Permissions in markup

`permission="..."` on an element or a component leaves it out for visitors without that permission. Its data isn't in their page either:

```rust
// ui/components/toolbar.lynrs
pub fn Toolbar() -> Node {
    return (
        <nav>
            <a href="/tasks">Tasks</a>
            <a href="/tasks/trash" permission="tasks.delete">Trash</a>
            {if is_allowed("reports.view") { <a href="/reports">Reports</a> }}
        </nav>
    );
}
```

`#[permission("reports.view")]` above a component does the same for the whole component. The function behind a button must check too: see
[Permissions](auth-and-middleware.md#permissions).

## Error codes

| Code | About |
| --- | --- |
| `LYNRS001` | Markup or Rust that can't be read: a tag that isn't closed |
| `LYNRS002` | `html={...}` and children in one element |
| `LYNRS003` | `state()`, `context()`, `live()` or `call()` in the wrong place, or written in another way |
| `LYNRS004` | `permission={...}`: it takes a key in quotes |
| `LYNRS005` | `srcdoc` |
| `LYNRS006` | `onclick`, or a handler that isn't a closure |
| `LYNRS010` | One name or one URL twice, or a file in `ui/pages` with several components and no `#[route]` |
| `LYNRS011` | A guard that would not run: [Auth](auth-and-middleware.md#protecting-functions-endpoints-and-pages) |
| `LYNRS012` | The browser can't run this: [Rust in the Browser](browser-stdlib.md) |
| `LYNRS013` | A component that doesn't exist, has the wrong attributes, or stands where the browser renders |
| `LYNRS014` | Something that depends on state and can't be followed, or a condition the server can't decide |
| `LYNRS015` | `live()` with something else than a function of yours, or a channel that depends on state |
| `LYNRS016` | A parameter that can't come from outside |

## Common mistakes

| What you see | Cause |
| --- | --- |
| `<Counter> is in markup the browser renders again when the state changes` | A component tag inside an `if` or a list that reads state. Keep it outside, and put the condition in the component |
| `is no Result, so there is no Ok(...) to match (LYNRS012)` | `match` with `Ok` and `Err` on a server function that doesn't return a `Result` |
| `` `label` is computed again each time the component renders `` | A handler changes a local that isn't a state. Make it `state(...)` |
| `` state variable `n` is computed in the component body and also changed in an event handler `` | Both give it a value. Let the handler change `n`, and compute another variable from it |
| `` `n` is a state: it changes in an event handler `` | The body of the component changes a variable of `context()`, `live()` or `call()` |
| Nothing happens after a click, and the console says `notes() failed` or shows your error's text | The server function returned an error that the handler doesn't look at. Use `match` |
| `the browser can't write a value that way: it knows {}, {:.2} of an f64, and widths like {:>8} and {:03}` | `{:?}` in a `format!` that follows state |
