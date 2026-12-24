# JSON Endpoints and Validation

A function with `#[route]` that doesn't return `Node` is an endpoint: an address for other programs, forms and downloads. The parts of your own pages don't
need one, as event handlers call [server functions](components.md#server-functions) directly.

```rust
// ui/api/teas.lynrs
#[derive(Clone)]
pub struct Tea {
    pub id: i64,
    pub name: String,
    pub price: f64,
}

fn teas() -> Vec<Tea> {
    vec![Tea { id: 1, name: "Sencha".into(), price: 4.5 }, Tea { id: 2, name: "Assam".into(), price: 3.0 }]
}

#[route("GET", "/api/teas")]
pub fn list_teas(q: Option<String>, max: Option<f64>) -> Vec<Tea> {
    let q = q.unwrap_or_default().to_lowercase();
    teas().into_iter().filter(|t| t.name.to_lowercase().contains(&q) && t.price <= max.unwrap_or(f64::MAX)).collect()
}

#[route("GET", "/api/teas/{id}")]
pub fn show_tea(id: i64) -> Result<Tea, RpcError> {
    teas().into_iter().find(|t| t.id == id).ok_or_else(|| RpcError::not_found("No such tea"))
}

#[route("POST", "/api/teas")]
pub fn add_tea(name: String, price: f64) -> Result<Tea, String> {
    if name.trim().is_empty() { return Err("A tea needs a name".into()); }
    Ok(Tea { id: 3, name, price })
}
```

```bash
curl 'http://127.0.0.1:8080/api/teas?max=4'
# [{"id":2,"name":"Assam","price":3}]
curl http://127.0.0.1:8080/api/teas/9
# {"error":"No such tea"}                                      404
curl -d 'name=Mint&price=2.5' http://127.0.0.1:8080/api/teas
# {"id":3,"name":"Mint","price":2.5}
curl -H 'Content-Type: application/json' -d '{"name":"Mint","price":"cheap"}' http://127.0.0.1:8080/api/teas
# {"error":"price must be a number"}                           400
```

The file can be in any folder under `ui/`. The method is one of `GET`, `POST`, `PUT`, `PATCH`, `DELETE`, or `ANY`. A known address asked with another
method is a 404.

## Parameters

Each parameter is looked for by its name in the address (`{id}`), the query, the fields of a form, and the fields of a JSON body, in this order.

| Type | |
| --- | --- |
| `String`, `&str`, numbers, `bool` | Text is converted: `?max=4` is an `f64` |
| `Option<T>` | `None` when it is missing. Without `Option`, a missing value is a 400: `name must be a string` |
| `Vec<T>`, structs, `Json` | From a JSON body |
| `UploadedFile` | A [file](uploads-and-storage.md) of a form |
| `&Request` | The whole [request](#the-request) |

A struct as a parameter is one field of the body. To read the body as one struct:

```rust
// ui/api/orders.lynrs
#[derive(Clone)]
pub struct Order {
    pub tea: i64,
    pub count: i64,
    pub note: Option<String>,
}

#[route("POST", "/api/orders")]
pub fn add_order(req: &Request) -> Result<Json, RpcError> {
    let body = req.json().map_err(|_| RpcError::bad_request("Send JSON"))?;
    let order = Order::from_json(&body).map_err(RpcError::bad_request)?;
    Ok(Json::from_pairs([("total", Json::from(order.count * 3)), ("note", order.note.to_json())]))
}
```

Structs and plain enums of `.lynrs` files have `from_json` and `to_json` when all their fields do; see [what a state can hold](components.md#state).

## Responses

| The function returns | The answer |
| --- | --- |
| A struct, `Vec`, map, number, `bool`, `Json` | JSON |
| `String`, `&'static str` | `text/plain` |
| nothing | 204, empty |
| `Response` | As you made it |
| `Result<T, E>` | `T` as above, or `{"error": "..."}`. Which `E` gives which text is in [Errors](components.md#errors) |

```rust
// ui/api/files.lynrs
#[route("GET", "/export.csv")]
pub fn export() -> Response {
    let mut res = Response::bytes(200, "text/csv; charset=utf-8", "id,name\n1,Sencha\n".into());
    let _ = res.set_header("Content-Disposition", "attachment; filename=\"teas.csv\"");
    res
}

#[route("POST", "/api/teas/{id}/buy")]
pub fn buy(id: i64) -> Result<Response, String> {
    Response::redirect(&format!("/orders/{id}"), 303)
}
```

| | |
| --- | --- |
| `Response::json(201, &value)`, `text(200, "...")`, `html(200, "...")`, `bytes(200, "image/png", data)`, `new(204, vec![])` | A body with its status |
| `Response::redirect("/path", 303)` | Within the app. Another address is an `Err`, so a `?next=` from a link can't send visitors away. Characters outside ASCII go out percent-encoded, in every redirect: `/č` is `Location: /%C4%8D` |
| `Response::redirect_external("https://...", 302)` | To another site |
| `res.set_header(name, value)`, `res.append_header(name, value)` | `Err` for a line break in the value. Other characters are sent as UTF-8; percent-encode what a program reads that expects ASCII |
| `res.set_cookie(name, value, &options)` | [Cookies](auth-and-middleware.md#cookies) |

A response is sent in one piece. Streams and server-sent events aren't possible.

## The request

| | |
| --- | --- |
| `req.method`, `req.path` | |
| `req.param("id")`, `req.query_param("q")`, `req.header("accept")`, `req.cookie("who")` | `Option<&str>` |
| `req.form`, `req.files` | The fields and files of a form |
| `req.body`, `req.body_str()`, `req.json()` | The body: bytes, text, parsed |
| `req.visitor()`, `req.is_https` | The visitor's address, and whether they use HTTPS, as a [trusted proxy](building-and-deploying.md#https-and-the-proxy) says |

A body can be 10 MB (a 413 otherwise); `s.app.max_upload_bytes = 50 * 1024 * 1024;` in the [setup file](getting-started.md#the-setup-file) allows more. It is read
into memory.

## Validation

`validate` checks a JSON value against rules and gives back the fields that have rules, and no others:

```rust
// ui/pages/contact.lynrs
use lyn::validation::validate;

#[derive(Clone)]
pub struct Sent {
    pub ok: bool,
    pub email_error: String,
    pub text_error: String,
}

pub fn send_message(email: &str, text: &str) -> Sent {
    let form = Json::from_pairs([("email", email.to_json()), ("text", text.to_json())]);
    match validate(&form, &[("email", "required|email"), ("text", "required|min:10|max:2000")]) {
        Ok(clean) => {
            println!("from {}", clean["email"].as_str().unwrap_or(""));
            Sent { ok: true, email_error: String::new(), text_error: String::new() }
        }
        Err(e) => {
            let first = |field: &str| e.errors.get(field).map_or(String::new(), |m| m[0].clone());
            Sent { ok: false, email_error: first("email"), text_error: first("text") }
        }
    }
}

pub fn Contact() -> Node {
    let mut email = state("");
    let mut text = state("");
    let mut sent = state(Sent { ok: false, email_error: String::new(), text_error: String::new() });

    return (
        <form onSubmit={|e| { e.prevent_default(); sent = send_message(email, text); }}>
            <input value={email} onInput={|e| email = e.target.value} placeholder="Email" />
            <small>{sent.email_error}</small>
            <textarea value={text} onInput={|e| text = e.target.value}></textarea>
            <small>{sent.text_error}</small>
            <button>Send</button>
            {if sent.ok { <p>Thank you</p> }}
        </form>
    );
}
```

A handler that calls a server function sees only the text of an error, so the fields' messages are part of the result here. An endpoint can give them with
`RpcError::validation(...)`, and [`call()`](components.md#requests-call) on the page has them in its error data.

| Rule | Passes |
| --- | --- |
| `required` | A value that isn't `null`, empty or only spaces |
| `nullable` | `null` or a missing field; the other rules are skipped then |
| `sometimes` | A missing field |
| `string`, `integer`, `numeric`, `boolean`, `array` | The type. Numbers and booleans can be text: `"5"` is an `integer` |
| `min:3`, `max:80`, `between:1,10` | The number, with `integer` or `numeric` beside it; otherwise the number of characters or items |
| `in:small,large`, `not_in:root,admin` | One of these, or none of them |
| `email`, `url`, `uuid`, `alpha`, `alpha_num` | The form. `email` is one address without a name, and `url` is `http` or `https` with a host |
| `confirmed` | The same as the field `password_confirmation`, for `password` |

Rules are separated by `|`. A rule that doesn't exist is an error for every value: `Unknown validation rule 'emial' on field 'email'`. A missing field without
`required` passes. Values aren't converted: `"5"` stays text in the result.

Messages are in English, such as `The email field is required.` `e.message` is the first one, and `e.to_rpc_error()` an `RpcError` with it, status 422.

## Requests from other sites

A form or script on another site can't send `POST`, `PUT`, `PATCH` or `DELETE` requests to the app with a visitor's cookies. They get a 403,
`Cross-site state-changing request refused`. Programs that aren't browsers aren't affected, nor are requests with `Authorization: Bearer ...`.

To let pages of another site read your endpoints, allow it in the setup file:

```rust
// in setup()
use lyn::http::Cors;

s.app.with_cors(Cors {
    allowed_origins: vec!["https://shop.example.com".into()],
    allow_credentials: false,
    ..Cors::default()
});
s.app.trusted_origins = vec!["https://shop.example.com".into()]; // may also send POST and the like
```

`"*"` allows every site to read, and doesn't work together with `allow_credentials`. Every answer says so then, also one to a request without an `Origin`, so a cache can keep one for all.

## Calling other services

```rust
// ui/api/rates.lynrs
use lyn::http::{OutboundClient, OutboundRequest};

#[route("GET", "/api/rate")]
pub fn rate() -> Result<Json, RpcError> {
    let req = OutboundRequest::new("GET", "https://rates.example.com/eur.json").header("Accept", "application/json").timeout_ms(2000);
    let res = OutboundClient::new().send(&req).map_err(|e| RpcError::new(502, e))?;
    Json::parse(&res.body_string()).map_err(|_| RpcError::new(502, "That was no JSON"))
}
```

With `https://`, the certificate and the name in it are checked, with TLS 1.2 or newer; there is no switch to turn that off. Redirects aren't followed, and an answer can be 16 MB (`client.max_response_bytes`).

**An address that a visitor gives** can point into your own network. `public_only()` refuses those:

```rust
// ui/api/hooks.lynrs
use lyn::http::{OutboundClient, OutboundRequest};

#[auth]
#[route("POST", "/api/hook")]
pub fn try_hook(url: String) -> Result<i64, RpcError> {
    let req = OutboundRequest::new("POST", url).body(b"{}".to_vec());
    let res = OutboundClient::new().public_only().send(&req).map_err(|_| RpcError::new(422, "That address doesn't answer"))?;
    Ok(res.status as i64)
}
```

It looks at the address that it connects to, so a name that leads to `127.0.0.1` or `10.0.0.5` is refused too.

| | |
| --- | --- |
| Where the checks come from | The system: its TLS library, and the authorities it trusts. Linux needs [two packages](building-and-deploying.md#what-to-copy-to-the-server) |
| An authority of your own network | `LYN_CA_FILE=ca.pem` in `.env`: its certificate counts as well, for all connections |
| `The certificate of ... has expired`, `... is for another host` and the like | Nothing was sent. It is for the other side to mend |

## Working with Json

| | |
| --- | --- |
| `Json::parse(text)` | At most 64 levels deep |
| `Json::object()`, then `j.insert("id", Json::from(7))` | An object, in the order of insertion |
| `Json::from_pairs([("id", Json::from(7))])` | The same at once |
| `value.to_json()` | Of any value that can be sent |
| `j.get("id")`, `as_i64()`, `as_f64()`, `as_str()`, `as_bool()`, `as_array()`, `is_null()` | `Option`s |
| `j.to_json_string()` | Text |

## Common mistakes

| What you see | Cause |
| --- | --- |
| `{"error":"name must be a string"}` | It is missing. Use `Option<String>`, or send it. JSON needs the header `Content-Type: application/json` |
| `{"error":"order must be an object"}` | A struct parameter is one field of the body: see [Parameters](#parameters) |
| ``  `order` of save() is a &mut Order, which a request can't give `` | A type that can't come from outside (`LYNRS016`) |
| `` `MyError` can't be the error of a function the browser calls `` | Return `String`, `RpcError` or `Box<dyn std::error::Error>` |
