# Uploads and Storage

A file comes in through a form that posts to an [endpoint](endpoints.md) with a parameter of type `UploadedFile`. Keep it on a disk: a folder, memory, or a service
with the S3 interface. To send a file without leaving the page, and show how far it is, use [`call()`](components.md#requests-call).

```rust
// setup.rs
use std::sync::OnceLock;
use lyn::storage::LocalDisk;
use lyn::Setup;

static DISK: OnceLock<LocalDisk> = OnceLock::new();

pub fn disk() -> &'static LocalDisk {
    DISK.get().expect("setup() makes the disk")
}

pub fn setup(s: &mut Setup) -> Result<(), String> {
    let _ = DISK.set(LocalDisk::new("storage", s.env.get("APP_SECRET"))?);
    s.app.max_upload_bytes = 20 * 1024 * 1024; // the default is 10 MB
    Ok(())
}
```

```rust
// ui/pages/photos.lynrs
use crate::bootstrap::disk;
use lyn::storage::Disk;

#[route("GET", "/photos")]
pub fn Photos() -> Node {
    let names = disk().list("photos/").unwrap_or_default();
    return (
        <main>
            <form method="post" action="/photos" enctype="multipart/form-data">
                <input type="file" name="photo" accept="image/*" required />
                <input name="title" placeholder="Title" />
                <button>Upload</button>
            </form>
            <p class="error">{Page::query("error", "")}</p>
            <ul>{names.iter().map(|n| <li><img src={format!("/files/{}", n.trim_start_matches("photos/"))} alt="" /></li>)}</ul>
        </main>
    );
}

#[route("POST", "/photos")]
pub fn add_photo(photo: UploadedFile, title: Option<String>) -> Result<Response, String> {
    if let Err(e) = photo.validate(5 * 1024 * 1024, &["image/png", "image/jpeg", "image/webp"]) {
        return Response::redirect(&format!("/photos?error={}", url_encode(e)), 303);
    }
    let name = format!("photos/{}.{}", &photo.sha256_hex()[..24], photo.safe_extension());
    disk().put(&name, &photo.bytes)?;
    println!("{} as {name}, called {title:?}", photo.original_name);
    Response::redirect("/photos", 303)
}

#[route("GET", "/files/{name}")]
pub fn photo_file(name: &str) -> Result<Response, RpcError> {
    let found = disk().get(&format!("photos/{name}")).map_err(RpcError::bad_request)?;
    let data = found.ok_or_else(|| RpcError::not_found("No such file"))?;
    let kind = lyn::http::sniff_mime(&data);
    Ok(Response::bytes(200, kind, data))
}
```

The form works without JavaScript. Event handlers can't send files to a server function, and there is no progress to show.

## Checking files

Never trust the name or the type that the browser sends. `UploadedFile` looks at the first bytes itself:

| | |
| --- | --- |
| `file.validate(max_bytes, &["image/png"])` | Checks the size and the real type. The messages are for the visitor: `Upload MIME type 'text/plain' is not allowed` |
| `file.sniffed_mime` | `image/png`, `image/jpeg`, `image/gif`, `image/webp`, `application/pdf`, `application/zip`, `application/gzip`, `text/plain`, or `application/octet-stream` |
| `file.safe_extension()` | The extension for that type: `png`, `jpg`, ..., `txt`, `bin` |
| `file.original_name` | The visitor's name for it, without folders and control characters. To show, not to store under |
| `file.client_mime` | What the browser claims |
| `file.bytes`, `file.size()`, `file.sha256_hex()` | |
| `file.store("folder")` | Writes it under the hash of its content, and gives the path. For a folder outside `public/` |

HTML and SVG files count as `text/plain`, so a stored one is never shown as a page of your site. A file is in memory as a whole while the request runs.

Several files of one field:

```rust
// ui/api/attachments.lynrs
#[route("POST", "/attachments")]
pub fn attach(req: &Request) -> Vec<String> {
    req.files.iter().filter(|f| f.field_name == "files").map(|f| format!("{} {}", f.original_name, f.size())).collect()
}
```

A form can have 1000 parts and 100 files; what comes after is left out, and `req.multipart_truncated` is `true`.

## With progress

[`call()`](components.md#requests-call) sends a file from a handler, as the field `file`, and says how far it is:

```rust
// ui/pages/send.lynrs
#[route("POST", "/api/send")]
pub fn api_send(file: &UploadedFile) -> Result<String, String> {
    if file.size() > 5_000_000 { return Err("At most 5 MB, please".into()); }
    Ok(format!("Got {} ({} bytes)", file.original_name, file.size()))
}

#[route("GET", "/send")]
pub fn Send() -> Node {
    let (done, _, error, sending, upload, progress, ..) = call::<String>(post("/api/send"));
    return (
        <main>
            <input type="file" onChange={|e| if let Some(file) = e.target.files.first() { upload(file); }} />
            {if sending { <progress max="100" value={progress}></progress> }}
            <p>{done.unwrap_or("".to_string())} {error}</p>
        </main>
    );
}
```

## A preview

```rust
// ui/components/avatar.lynrs
pub fn AvatarField() -> Node {
    let mut preview = state("");
    return (
        <label>
            <input type="file" name="avatar" accept="image/*"
                   onChange={|e| if let Some(file) = e.target.files.first() { preview = window.URL.createObjectURL(file); }} />
            {if preview != "" { <img src={preview} width="120" alt="Preview" /> }}
        </label>
    );
}
```

```rust
// ui/pages/profile.lynrs
pub fn Profile() -> Node {
    return (<form method="post" action="/attachments" enctype="multipart/form-data"><AvatarField /><button>Save</button></form>);
}
```

## Disks

All disks have these, with `use lyn::storage::Disk;`:

| | |
| --- | --- |
| `put(key, &bytes)` | Writes, also over what is there |
| `get(key)` | `Option<Vec<u8>>` |
| `exists(key)`, `delete(key)` | `bool` |
| `list("photos/")` | The keys that start so |

A key is a path like `photos/3.png`. One with `..`, `\`, `?`, `#` or a leading `/` is refused: `Invalid path segment in storage key '../x'`.

- **`LocalDisk::new("storage", secret)`** keeps files in a folder, which only the app's user can read. The secret is for [links](#links-that-expire), 32 bytes or more; `None` without
  them. Links in the folder that lead out of it are refused.
- **`MemoryDisk::new()`** is for tests.

## Links that expire

To give someone a private file for a while, without signing in:

```rust
// ui/api/invoices.lynrs
use crate::bootstrap::disk;
use lyn::storage::Disk;

#[route("POST", "/invoices/{id}/link")]
pub fn invoice_link(id: i64) -> Result<String, String> {
    disk().temporary_url("/download", &format!("invoices/{id}.pdf"), 600)
}

#[route("GET", "/download/invoices/{file}")]
pub fn download(file: &str, expires: u64, signature: &str) -> Result<Response, RpcError> {
    let key = format!("invoices/{file}");
    disk().verify_temporary_url(&key, expires, signature).map_err(RpcError::forbidden)?;
    let data = disk().get(&key).map_err(RpcError::bad_request)?.ok_or_else(|| RpcError::not_found("No such file"))?;
    let mut res = Response::bytes(200, "application/pdf", data);
    let _ = res.set_header("Content-Disposition", "attachment");
    Ok(res)
}
```

The link is like `/download/invoices/7.pdf?expires=1797539000&signature=...`. A changed or old one gives a 403: `Invalid storage URL signature`, `Signed storage URL has
expired`. In a real app, `invoice_link` also checks who is asking.

## S3

```rust
// in setup()
use lyn::storage::{Disk, S3Disk};

let key = s.env.get_or("S3_KEY", "");
let secret = s.env.get_or("S3_SECRET", "");
let photos = S3Disk::new("https://s3.eu-central-1.amazonaws.com", "photos", "eu-central-1", key, secret);
if s.production {
    photos.put("a/1.txt", b"hello")?;
    let data: Option<Vec<u8>> = photos.get("a/1.txt")?;
    let link = photos.temporary_url("a/1.txt", 600)?;      // for ten minutes, seven days at most
    println!("{} {link}", data.is_some());
}
```

Amazon S3, Cloudflare R2 (region `auto`), MinIO and others with the same interface. It is a `Disk`, so `put`, `get`, `exists`, `delete` and `list` work as for a `LocalDisk`, and code that takes a `&dyn Disk` takes both.

- `temporary_url` makes a link that works without keys: check who is asking before you give it away.
- `photos.session_token = Some(...)` is for keys that end after a while.
- A file is read whole, 256 MB at most.

## Common mistakes

| What you see | Cause |
| --- | --- |
| `{"error":"photo must be a file"}` | The form has no `enctype="multipart/form-data"`, or the field another name |
| `{"error":"Payload Too Large"}` | More than `max_upload_bytes`. A web server in front has a limit of its own |
| `no method named put found` | `use lyn::storage::Disk;` is missing |
| `Weak secret: expected at least 32 bytes, got 5` | `APP_SECRET` is too short for links |
