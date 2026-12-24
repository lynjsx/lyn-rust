//! HTTP Response builder with header/cookie CR/LF/NUL validation (H-08), local-only redirects (H-09),
//! Secure/HttpOnly/SameSite cookie defaults (H-11), and zero version disclosure (H-04).

use crate::http::security::{ascii_address, is_clean_address, is_local_redirect, is_safe_header_value, is_token};
use crate::json::Json;

#[derive(Debug, Clone)]
pub struct CookieOptions {
    pub path: String,
    pub max_age: Option<i64>,
    pub http_only: bool,
    pub secure: bool,
    pub same_site: String,
}

impl Default for CookieOptions {
    fn default() -> Self {
        Self {
            path: "/".to_string(),
            max_age: None,
            http_only: true,
            secure: false,
            same_site: "Lax".to_string(),
        }
    }
}

#[derive(Debug, Clone)]
pub struct Response {
    pub status: u16,
    pub headers: Vec<(String, String)>,
    pub body: Vec<u8>,
}

impl Response {
    pub fn new(status: u16, body: impl Into<Vec<u8>>) -> Self {
        Self {
            status,
            headers: Vec::new(),
            body: body.into(),
        }
    }

    pub fn text(status: u16, body: impl Into<String>) -> Self {
        let mut r = Self::new(status, body.into().into_bytes());
        let _ = r.set_header("Content-Type", "text/plain; charset=utf-8");
        r
    }

    pub fn html(status: u16, body: impl Into<String>) -> Self {
        let mut r = Self::new(status, body.into().into_bytes());
        let _ = r.set_header("Content-Type", "text/html; charset=utf-8");
        r
    }

    pub fn json(status: u16, value: &Json) -> Self {
        let mut r = Self::new(status, value.to_json_string().into_bytes());
        let _ = r.set_header("Content-Type", "application/json; charset=utf-8");
        r
    }

    pub fn json_raw(status: u16, raw: impl Into<String>) -> Self {
        let mut r = Self::new(status, raw.into().into_bytes());
        let _ = r.set_header("Content-Type", "application/json; charset=utf-8");
        r
    }

    pub fn bytes(status: u16, content_type: &str, data: Vec<u8>) -> Self {
        let mut r = Self::new(status, data);
        let _ = r.set_header("Content-Type", content_type);
        r
    }

    /// Local-only redirect (H-08 & H-09). Refuses cross-origin URLs and control chars.
    pub fn redirect(location: &str, status: u16) -> Result<Self, String> {
        if !is_safe_header_value(location) {
            return Err("Redirect location contains forbidden CR/LF/NUL characters".to_string());
        }
        if !is_local_redirect(location) {
            return Err(format!(
                "Cross-origin redirect '{}' refused; use Response::redirect_external()",
                location
            ));
        }
        let mut r = Self::new(status, Vec::new());
        r.set_header("Location", location)?;
        Ok(r)
    }

    /// Explicit external redirect (still refuses a space in front, control characters and dangerous URL schemes).
    pub fn redirect_external(location: &str, status: u16) -> Result<Self, String> {
        if !is_clean_address(location) {
            return Err("The address of a redirect has no space in front and no control characters: a browser leaves them out, and goes elsewhere".to_string());
        }
        if crate::core::safe_url(location, "href") != location {
            return Err("Unsafe redirect URL scheme".to_string());
        }
        let mut r = Self::new(status, Vec::new());
        r.set_header("Location", location)?;
        Ok(r)
    }

    /// Sets (replaces) a header after validating name and value against CR/LF/NUL splitting (H-08).
    pub fn set_header(&mut self, name: &str, value: &str) -> Result<&mut Self, String> {
        if !is_token(name) {
            return Err(format!("Invalid header name: '{}'", name));
        }
        if !is_safe_header_value(value) {
            return Err(format!("Unsafe control characters in header '{}'", name));
        }
        // Never allow X-Powered-By version disclosure (H-04)
        if name.eq_ignore_ascii_case("x-powered-by") {
            return Ok(self);
        }
        self.headers.retain(|(k, _)| !k.eq_ignore_ascii_case(name));
        self.headers.push((name.to_string(), value.to_string()));
        Ok(self)
    }

    /// Appends a header (e.g., multiple `Set-Cookie` headers) with CR/LF/NUL checks (H-08).
    pub fn append_header(&mut self, name: &str, value: &str) -> Result<&mut Self, String> {
        if !is_token(name) {
            return Err(format!("Invalid header name: '{}'", name));
        }
        if !is_safe_header_value(value) {
            return Err(format!("Unsafe control characters in header '{}'", name));
        }
        self.headers.push((name.to_string(), value.to_string()));
        Ok(self)
    }

    pub fn remove_header(&mut self, name: &str) {
        self.headers.retain(|(k, _)| !k.eq_ignore_ascii_case(name));
    }

    pub fn header(&self, name: &str) -> Option<&str> {
        self.headers
            .iter()
            .find(|(k, _)| k.eq_ignore_ascii_case(name))
            .map(|(_, v)| v.as_str())
    }

    pub fn set_cookie(&mut self, name: &str, value: &str, opts: &CookieOptions) -> Result<&mut Self, String> {
        if !is_token(name) {
            return Err(format!("Invalid cookie name: '{}'", name));
        }
        if !is_safe_header_value(value) || value.contains(';') {
            return Err("Invalid cookie value".to_string());
        }
        if !is_safe_header_value(&opts.path) || !is_safe_header_value(&opts.same_site) {
            return Err("Invalid cookie attributes".to_string());
        }
        let mut val = format!("{}={}; Path={}", name, value, opts.path);
        if let Some(age) = opts.max_age {
            val.push_str(&format!("; Max-Age={}", age));
        }
        if opts.http_only {
            val.push_str("; HttpOnly");
        }
        if opts.secure {
            val.push_str("; Secure");
        }
        if !opts.same_site.is_empty() {
            val.push_str(&format!("; SameSite={}", opts.same_site));
        }
        self.append_header("Set-Cookie", &val)
    }

    pub fn body_string(&self) -> String {
        String::from_utf8_lossy(&self.body).into_owned()
    }

    pub fn reason_phrase(status: u16) -> &'static str {
        match status {
            200 => "OK",
            201 => "Created",
            202 => "Accepted",
            204 => "No Content",
            206 => "Partial Content",
            301 => "Moved Permanently",
            302 => "Found",
            303 => "See Other",
            304 => "Not Modified",
            307 => "Temporary Redirect",
            308 => "Permanent Redirect",
            400 => "Bad Request",
            401 => "Unauthorized",
            403 => "Forbidden",
            404 => "Not Found",
            405 => "Method Not Allowed",
            409 => "Conflict",
            408 => "Request Timeout",
            410 => "Gone",
            412 => "Precondition Failed",
            413 => "Payload Too Large",
            415 => "Unsupported Media Type",
            416 => "Range Not Satisfiable",
            422 => "Unprocessable Entity",
            423 => "Locked",
            425 => "Too Early",
            428 => "Precondition Required",
            429 => "Too Many Requests",
            431 => "Request Header Fields Too Large",
            451 => "Unavailable For Legal Reasons",
            500 => "Internal Server Error",
            501 => "Not Implemented",
            502 => "Bad Gateway",
            503 => "Service Unavailable",
            504 => "Gateway Timeout",
            508 => "Loop Detected",
            200..=299 => "OK",
            _ => "Unknown",
        }
    }

    pub fn to_http1_bytes(&self) -> Vec<u8> {
        let mut head = format!(
            "HTTP/1.1 {} {}\r\n",
            self.status,
            Self::reason_phrase(self.status)
        );
        let mut has_cl = false;
        let mut has_conn = false;
        for (k, v) in &self.headers {
            // (a line break in what the app put into `headers` itself would begin another header)
            if !is_token(k) || !is_safe_header_value(v) {
                continue;
            }
            if k.eq_ignore_ascii_case("content-length") {
                has_cl = true;
            }
            if k.eq_ignore_ascii_case("connection") {
                has_conn = true;
            }
            head.push_str(k);
            head.push_str(": ");
            if k.eq_ignore_ascii_case("location") {
                head.push_str(&ascii_address(v));
            } else {
                head.push_str(v);
            }
            head.push_str("\r\n");
        }
        if !has_cl {
            head.push_str(&format!("Content-Length: {}\r\n", self.body.len()));
        }
        if !has_conn {
            head.push_str("Connection: close\r\n");
        }
        head.push_str("\r\n");
        let mut out = head.into_bytes();
        out.extend_from_slice(&self.body);
        out
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// What an app answers with has its name, also a status that few use.
    #[test]
    fn names_of_statuses() {
        for (status, name) in [(206, "Partial Content"), (208, "OK"), (408, "Request Timeout"), (410, "Gone"), (412, "Precondition Failed"), (416, "Range Not Satisfiable"), (423, "Locked"), (425, "Too Early"), (428, "Precondition Required"), (451, "Unavailable For Legal Reasons"), (599, "Unknown")] {
            let sent = String::from_utf8(Response::text(status, "").to_http1_bytes()).unwrap();
            assert!(sent.starts_with(&format!("HTTP/1.1 {status} {name}\r\n")), "{sent}");
        }
    }

    #[test]
    fn refuses_header_splitting_and_cross_origin_redirect() {
        let mut res = Response::text(200, "ok");
        assert!(res.set_header("X-Test", "bad\r\nInjected: 1").is_err());
        assert!(Response::redirect("https://evil.test", 302).is_err());
        assert!(Response::redirect("//evil.test", 302).is_err());
        assert!(Response::redirect("/login", 302).is_ok());
        assert!(Response::redirect_external("https://checkout.stripe.com/pay", 302).is_ok());
        // What a browser leaves out makes another site's address of these
        for c in ["\t", "\n", "\r", "\0", "\x01", "\x1f", "\x7f"] {
            for to in [format!("{c}//evil.test"), format!("/{c}/evil.test"), format!("/a{c}"), format!("{c}/a"), format!("https://ok.test/{c}")] {
                assert!(Response::redirect(&to, 302).is_err() && Response::redirect_external(&to, 302).is_err(), "{to:?}");
            }
        }
        for to in [" //evil.test", " /inside", "", "\\\\evil.test", "/\\evil.test", "http:/evil.test", "http:evil.test", "evil.test", "?a=1"] {
            assert!(Response::redirect(to, 302).is_err(), "{to:?}");
        }
        assert!(Response::redirect_external(" https://ok.test", 302).is_err() && Response::redirect_external("javascript:alert(1)", 302).is_err());
        let sent = Response::redirect("/a b?next=//x.test&t=\u{e9}", 302).unwrap();
        assert_eq!(sent.headers, [("Location".to_string(), "/a b?next=//x.test&t=\u{e9}".to_string())], "what was checked is kept");
    }

    /// What would end a header, or a cookie's value, and begin another is refused.
    #[test]
    fn names_and_values_of_headers() {
        let mut r = Response::json(200, &Json::Null);
        for (name, value) in [("X Y", "1"), ("", "1"), ("X:Y", "1"), ("X", "a\r\nSet-Cookie: b=1"), ("X", "a\0"), ("X\r\nY", "1")] {
            assert!(r.set_header(name, value).is_err() && r.append_header(name, value).is_err(), "{name:?} {value:?}");
        }
        r.set_header("X-Powered-By", "Lyn").unwrap();
        let (usual, odd) = (CookieOptions::default(), |path: &str, site: &str| CookieOptions { path: path.into(), same_site: site.into(), ..Default::default() });
        for (name, value, opts) in [("a b", "1", &usual), ("a;b", "1", &usual), ("a", "1; Path=/x", &usual), ("a", "1\n", &usual), ("a", "1", &odd("/\r\nX: 1", "Lax")), ("a", "1", &odd("/", "Lax\n"))] {
            assert!(r.set_cookie(name, value, opts).is_err(), "{name:?} {value:?}");
        }
        assert_eq!(r.headers.len(), 1);
        r.set_cookie("a", "1", &odd("/x", "")).unwrap().set_header("Connection", "keep-alive").unwrap().set_header("Content-Length", "4").unwrap();
        r.remove_header("CONTENT-type");
        assert_eq!(String::from_utf8(r.to_http1_bytes()).unwrap(), "HTTP/1.1 200 OK\r\nSet-Cookie: a=1; Path=/x; HttpOnly\r\nConnection: keep-alive\r\nContent-Length: 4\r\n\r\nnull");
        assert!(String::from_utf8(Response::new(308, "é").to_http1_bytes()).unwrap().starts_with("HTTP/1.1 308 Permanent Redirect\r\nContent-Length: 2\r\n"));
    }
}
