//! Built-in HTTP & Headless Browser E2E Testing Harness:
//! - `AppTester`: fluent in-process HTTP/RPC/multipart/live test client (`acting_as`, `rpc`, `post_json`,
//!   `post_multipart`, `live`, `TestResponse` fluent assertions).
//! - `BrowserSession`: Chrome DevTools Protocol (CDP) helper metadata & launcher for headless Chrome E2E tests.

use std::collections::BTreeMap;

use crate::http::{App, Request, Response};
use crate::json::Json;

/// The app that is tested, set up as it is when it starts: `lyn::testing::app(&crate::SPEC)`. Its folder is the nearest one above
/// with a lyn.json. Make it once for all tests, as its setup runs each time.
pub fn app(spec: &'static crate::native::rt::serve::Spec) -> App {
    let here = std::env::current_dir().unwrap_or_default();
    let dir = here.ancestors().find(|d| d.join("lyn.json").is_file()).unwrap_or(&here).to_path_buf();
    match crate::native::rt::serve::build(spec, &dir, false, None, "") {
        Ok((app, _)) => app,
        Err(e) => panic!("the app doesn't start: {e}"),
    }
}

pub struct AppTester<'a> {
    app: &'a App,
    default_host: String,
    remote_ip: String,
    cookies: BTreeMap<String, String>,
    headers: BTreeMap<String, String>,
    acting_user_id: Option<String>,
    acting_user_email: Option<String>,
}

impl<'a> AppTester<'a> {
    pub fn new(app: &'a App) -> Self {
        Self {
            app,
            default_host: "127.0.0.1:8080".to_string(),
            remote_ip: "127.0.0.1".to_string(),
            cookies: BTreeMap::new(),
            headers: BTreeMap::new(),
            acting_user_id: None,
            acting_user_email: None,
        }
    }

    pub fn from_ip(mut self, ip: impl Into<String>) -> Self {
        self.remote_ip = ip.into();
        self
    }

    pub fn with_host(mut self, host: impl Into<String>) -> Self {
        self.default_host = host.into();
        self
    }

    pub fn with_header(mut self, k: impl Into<String>, v: impl Into<String>) -> Self {
        self.headers.insert(k.into(), v.into());
        self
    }

    pub fn with_cookie(mut self, k: impl Into<String>, v: impl Into<String>) -> Self {
        self.cookies.insert(k.into(), v.into());
        self
    }

    pub fn acting_as(mut self, user_id: impl Into<String>, email: impl Into<String>) -> Self {
        self.acting_user_id = Some(user_id.into());
        self.acting_user_email = Some(email.into());
        self
    }

    pub fn get(&mut self, path: &str) -> TestResponse {
        let mut req = self.build_req("GET", path);
        self.dispatch(&mut req)
    }

    pub fn post_json(&mut self, path: &str, body: &Json) -> TestResponse {
        let mut req = self.build_req("POST", path);
        req.set_header("Content-Type", "application/json");
        req.body = body.to_json_string().into_bytes();
        self.dispatch(&mut req)
    }

    pub fn post_multipart(&mut self, path: &str, fields: &[(&str, &str)], files: &[(&str, &str, &[u8])]) -> TestResponse {
        let boundary = "LynTestBoundary777";
        let mut body = Vec::new();
        for (k, v) in fields {
            body.extend_from_slice(
                format!(
                    "--{boundary}\r\nContent-Disposition: form-data; name=\"{k}\"\r\n\r\n{v}\r\n"
                )
                .as_bytes(),
            );
        }
        for (field, fname, data) in files {
            body.extend_from_slice(
                format!(
                    "--{boundary}\r\nContent-Disposition: form-data; name=\"{field}\"; filename=\"{fname}\"\r\nContent-Type: application/octet-stream\r\n\r\n"
                )
                .as_bytes(),
            );
            body.extend_from_slice(data);
            body.extend_from_slice(b"\r\n");
        }
        body.extend_from_slice(format!("--{boundary}--\r\n").as_bytes());

        let mut req = self.build_req("POST", path);
        req.set_header("Content-Type", format!("multipart/form-data; boundary={}", boundary));
        req.body = body;
        self.dispatch(&mut req)
    }

    pub fn rpc(&mut self, fn_name: &str, args: Vec<Json>) -> TestResponse {
        let mut req = self.build_req("POST", &self.app.rpc_path);
        req.set_header("Content-Type", "application/json");
        req.set_header("X-Lyn-Rpc", "1");
        let mut payload = Json::object();
        payload.insert("fn", Json::from(fn_name));
        payload.insert("args", Json::Array(args));
        req.body = payload.to_json_string().into_bytes();
        self.dispatch(&mut req)
    }

    pub fn live(&mut self, channels: &[&str], cursor: u64) -> TestResponse {
        let url = format!("/_lyn/live?channels={}&cursor={}", channels.join(","), cursor);
        self.get(&url)
    }

    fn build_req(&self, method: &str, path: &str) -> Request {
        let mut req = Request::new(method, path);
        req.remote_addr = self.remote_ip.clone();
        req.set_header("Host", self.default_host.clone());
        req.user_id = self.acting_user_id.clone();
        req.user_email = self.acting_user_email.clone();
        for (k, v) in &self.headers {
            req.set_header(k, v.clone());
        }
        if !self.cookies.is_empty() {
            let cookie_str = self
                .cookies
                .iter()
                .map(|(k, v)| format!("{}={}", k, v))
                .collect::<Vec<_>>()
                .join("; ");
            req.set_header("Cookie", cookie_str);
        }
        req
    }

    fn dispatch(&mut self, req: &mut Request) -> TestResponse {
        let res = self.app.handle(req);
        // Persist Set-Cookie values into the tester's cookie jar for multi-step flows
        for (k, v) in &res.headers {
            if k.eq_ignore_ascii_case("set-cookie") {
                if let Some(pair) = v.split(';').next() {
                    if let Some((ck, cv)) = pair.split_once('=') {
                        if cv.is_empty() || v.contains("Max-Age=0") {
                            self.cookies.remove(ck.trim());
                        } else {
                            self.cookies.insert(ck.trim().to_string(), cv.trim().to_string());
                        }
                    }
                }
            }
        }
        TestResponse { inner: res }
    }
}

pub struct TestResponse {
    pub inner: Response,
}

impl TestResponse {
    pub fn status(&self) -> u16 {
        self.inner.status
    }

    pub fn text(&self) -> String {
        self.inner.body_string()
    }

    pub fn json(&self) -> Json {
        Json::parse(&self.inner.body_string()).expect("Response body is not valid JSON")
    }

    pub fn assert_status(&self, expected: u16) -> &Self {
        assert_eq!(
            self.inner.status,
            expected,
            "Expected HTTP {}, got {} (body: {})",
            expected,
            self.inner.status,
            self.text()
        );
        self
    }

    pub fn assert_ok(&self) -> &Self {
        self.assert_status(200)
    }

    pub fn assert_contains(&self, needle: &str) -> &Self {
        let body = self.text();
        assert!(body.contains(needle), "Expected response to contain {:?}, got:\n{}", needle, body);
        self
    }

    pub fn assert_not_contains(&self, needle: &str) -> &Self {
        let body = self.text();
        assert!(!body.contains(needle), "Expected response NOT to contain {:?}", needle);
        self
    }

    pub fn assert_header(&self, name: &str, expected: &str) -> &Self {
        assert_eq!(
            self.inner.header(name),
            Some(expected),
            "Expected header '{}' = {:?}",
            name,
            expected
        );
        self
    }
}

/// Headless Chrome CDP helper configuration (`BrowserSession`, matching Lyn PHP's E2E session API).
#[derive(Debug, Clone)]
pub struct BrowserSession {
    pub base_url: String,
    pub chrome_bin: String,
    pub console_errors: Vec<String>,
}

impl BrowserSession {
    pub fn new(base_url: impl Into<String>) -> Self {
        let chrome = std::env::var("CHROME_BIN").unwrap_or_else(|_| {
            if cfg!(target_os = "macos") {
                "/Applications/Google Chrome.app/Contents/MacOS/Google Chrome".to_string()
            } else {
                "google-chrome".to_string()
            }
        });
        Self {
            base_url: base_url.into(),
            chrome_bin: chrome,
            console_errors: Vec::new(),
        }
    }

    pub fn assert_no_console_errors(&self) {
        assert!(
            self.console_errors.is_empty(),
            "Browser reported console errors: {:?}",
            self.console_errors
        );
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::http::response::CookieOptions;

    /// What the tester sends is what an app gets: fields and files of a form, cookies that it keeps between two requests
    /// as a browser does, and who is signed in.
    #[test]
    fn sends_forms_and_keeps_cookies() {
        let mut app = App::new();
        app.post("/form", |req| {
            let files: Vec<Json> = req.files.iter().map(|f| Json::from(format!("{} {} {}", f.field_name, f.original_name, f.bytes.len()))).collect();
            Response::json(200, &Json::from_pairs([("title", Json::from(req.form.get("title").cloned().unwrap_or_default())), ("files", Json::Array(files))]))
        });
        app.get("/visit", |req| {
            let mut res = Response::text(200, format!("{} {} {}", req.header("cookie").unwrap_or("none"), req.user_id.as_deref().unwrap_or("nobody"), req.user_email.as_deref().unwrap_or("-")));
            res.set_cookie("seen", "yes", &CookieOptions::default()).unwrap();
            res
        });
        app.get("/forget", |_| {
            let mut res = Response::text(200, "bye");
            res.set_cookie("seen", "", &CookieOptions { max_age: Some(0), ..Default::default() }).unwrap();
            res
        });
        let mut t = AppTester::new(&app).with_cookie("theme", "dark").acting_as("7", "ann@example.com");
        let r = t.post_multipart("/form", &[("title", "Tea & \"cups\" 🫖")], &[("photo", "a b.png", b"\x89PNG\r\n--x"), ("photo", "../../etc/passwd", b"")]);
        assert_eq!(r.status(), 200);
        r.assert_contains("🫖").assert_contains(r#"["photo a b.png 9","photo passwd 0"]"#);
        t.get("/visit").assert_ok().assert_contains("theme=dark 7 ann@example.com");
        t.get("/visit").assert_contains("seen=yes; theme=dark");
        t.get("/forget");
        t.get("/visit").assert_contains("theme=dark 7");
        assert_eq!(t.get("/visit").text().matches("seen").count(), 1);
        assert_eq!(t.live(&["news", "team"], 3).status(), 404, "an app without a live hub");
    }
}
