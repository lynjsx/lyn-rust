# UI Components

A component is a file in your project, so a library of components is a set of files to copy and change. `lynrs` can add a few, and this page has some more.

## The kit

```bash
lynrs ui:list
lynrs ui:add Pagination        # ui/components/Pagination.lynrs
```

These are small starting points, not finished parts:

| Component | What it has |
| --- | --- |
| `<Pagination total_pages={9} />` | Buttons and a page number in its own state. Nothing else follows the number: use [a list in pages](#a-table-with-search-sorting-and-pages) |
| `<Modal title="Terms" />` | A button that sets `data-open` on a box. You write the content and the CSS that hides it: `.lyn-modal:not([data-open]) { display: none }` |
| `<DataTable title="Orders" />` | A heading and a search field. No rows yet |
| `<VirtualList label="Rows" />` | A button that counts up by 25. No rows yet |
| `<CrudPanel resource="Orders" />` | A field and a button, for visitors with the permission `records.manage`. It saves nothing yet |

`ui:add` leaves a file that is there already alone, unless you add `--force`.

`lynrs make:crud product title price:float` writes a page `/product` that stores its rows, with permissions: see [make](cli.md#make).

## A table with search, sorting and pages

The server searches and sorts, so this works for any number of rows:

```rust
// ui/components/orders_table.lynrs
#[derive(Clone)]
pub struct OrderRow {
    pub id: i64,
    pub customer: String,
    pub total: f64,
}

#[derive(Clone)]
pub struct OrderQuery {
    pub search: String,
    pub by: String,
    pub descending: bool,
    pub page: i64,
}

#[derive(Clone)]
pub struct OrderPage {
    pub rows: Vec<OrderRow>,
    pub pages: i64,
}

fn all_orders() -> Vec<OrderRow> {
    (1..=25).map(|i| OrderRow { id: i, customer: format!("Customer {i}"), total: ((i * 7) % 25) as f64 }).collect()
}

pub fn find_orders(q: OrderQuery) -> OrderPage {
    let size = 10;
    let search = q.search.trim().to_lowercase();
    let mut rows = all_orders(); // or a query: see the database guide
    rows.retain(|r| r.customer.to_lowercase().contains(&search));
    match q.by.as_str() {
        "total" => rows.sort_by(|a, b| a.total.total_cmp(&b.total)),
        _ => rows.sort_by_key(|r| r.id),
    }
    if q.descending { rows.reverse(); }
    let pages = (rows.len() as i64 + size - 1) / size;
    let rows = rows.into_iter().skip((q.page.max(0) * size) as usize).take(size as usize).collect();
    OrderPage { rows, pages }
}

pub fn OrdersTable() -> Node {
    let first = OrderQuery { search: String::new(), by: "id".into(), descending: false, page: 0 };
    let mut q = state(first.clone());
    let mut found: OrderPage = state(find_orders(first));
    let sort = |by: &str| {
        q.descending = q.by == by && !q.descending;
        q.by = by;
        q.page = 0;
        found = find_orders(q);
    };
    let go = |page: i64| { q.page = page; found = find_orders(q); };

    return (
        <section>
            <input type="search" placeholder="Search" value={q.search}
                   onInput={|e| { q.search = e.target.value; q.page = 0; found = find_orders(q); }} />
            <table>
                <thead>
                    <tr>
                        <th><button onClick={|| sort("id")}>Order</button></th>
                        <th>Customer</th>
                        <th><button onClick={|| sort("total")}>Total</button></th>
                    </tr>
                </thead>
                <tbody>
                    {found.rows.iter().map(|r| <tr key={r.id}><td>{r.id}</td><td>{r.customer}</td><td>{format!("{:.2}", r.total)}</td></tr>)}
                </tbody>
            </table>
            <button disabled={q.page == 0} onClick={|| go(q.page - 1)}>Back</button>
            <span class="page">Page {q.page + 1} of {max(1, found.pages)}</span>
            <button disabled={q.page + 1 >= found.pages} onClick={|| go(q.page + 1)}>Next</button>
        </section>
    );
}
```

## Dialog

The browser's `<dialog>` closes with Escape and keeps the focus inside:

```rust
// ui/components/dialog.lynrs
pub fn ConfirmDelete(what: &str, children: Node) -> Node {
    let mut gone = state(false);
    return (
        <section>
            <button disabled={gone} onClick={|e| e.target.nextElementSibling.showModal()}>Delete</button>
            <dialog>
                <h2>Delete {what}?</h2>
                {children}
                <button onClick={|e| { gone = true; e.target.parentElement.close(); }}>Delete</button>
                <button onClick={|e| e.target.parentElement.close()}>Cancel</button>
            </dialog>
            <p>{if gone { "Deleted" } else { "" }}</p>
        </section>
    );
}
```

## Tabs

```rust
// ui/components/tabs.lynrs
pub fn Tabs(first: Node, second: Node) -> Node {
    let mut tab = state(0);
    let names = ["Description", "Shipping"];
    return (
        <section>
            <div role="tablist">
                {names.iter().enumerate().map(|(i, name)| (
                    <button role="tab" aria-selected={tab == i} class={cx("tab", { "on": tab == i })} onClick={|| tab = i}>{name}</button>
                ))}
            </div>
            <div role="tabpanel" hidden={tab != 0}>{first}</div>
            <div role="tabpanel" hidden={tab != 1}>{second}</div>
        </section>
    );
}
```

```rust
// ui/pages/index.lynrs
pub fn Index() -> Node {
    return (
        <main>
            <OrdersTable />
            <ConfirmDelete what="order 7"><p>This can't be undone.</p></ConfirmDelete>
            <Tabs first={<p>Green tea from Uji.</p>} second={<p>Two days.</p>} />
        </main>
    );
}
```

Both panels are in the page, and `hidden` shows one: what a component gets from outside is rendered by the server, so it must stay where it is.

## Layers

`lyn::ui::ZIndex` has numbers for `z-index`, so that a tooltip is above a dialog everywhere:

```rust
// ui/components/toast.lynrs
pub fn Toast(text: &str) -> Node {
    let z = lyn::ui::ZIndex::get("toast", 0);
    return (<div class="toast" style={{ "z-index": z }}>{text}</div>);
}
```

`base` 0, `sticky` 100, `dropdown` 200, `overlay` 300, `drawer` 400, `modal` 500, `popover` 600, `toast` 700, `tooltip` 800. The second argument is added.

## Sharing components

```bash
lynrs ui:export Pagination pagination.lyn-ui.json
lynrs ui:install pagination.lyn-ui.json
```

The bundle is a JSON file with the source of one component from `ui/components/`, or of the file that you name (`ui/shop/basket.lynrs`), of at most 200,000 bytes. When it uses other components of the project, they are named under `requires`, and have to be there before it is installed. Read the source before you install one from someone else: it becomes part of your app, with all that Rust can do.
`ui:install` doesn't write over a component of the same name, unless you add `--force`.
