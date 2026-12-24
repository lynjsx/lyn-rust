//! HTTP Request representation, query/cookie/form/multipart parsing, and hardened `UploadedFile` (H-06, H-12, H-29).

use std::collections::BTreeMap;
use std::fs;
use std::path::{Path, PathBuf};

use crate::crypto::sha256_hex;
use crate::http::security::{client_ip_from_forwarded, is_loopback_ip, percent_decode};
use crate::json::{Json, JsonError};

pub const MAX_MULTIPART_PARTS: usize = 1000;
pub const MAX_MULTIPART_FILES: usize = 100;
pub const MAX_UPLOAD_BYTES_DEFAULT: usize = 10 * 1024 * 1024; // 10 MiB

#[derive(Debug, Clone)]
pub struct UploadedFile {
    pub field_name: String,
    pub original_name: String,
    pub client_mime: String,
    pub sniffed_mime: String,
    pub bytes: Vec<u8>,
}

impl UploadedFile {
    pub fn new(
        field_name: impl Into<String>,
        client_name: impl Into<String>,
        client_mime: impl Into<String>,
        bytes: Vec<u8>,
    ) -> Self {
        let sniffed = sniff_mime(&bytes).to_string();
        Self {
            field_name: field_name.into(),
            original_name: Self::safe_name(&client_name.into()),
            client_mime: client_mime.into(),
            sniffed_mime: sniffed,
            bytes,
        }
    }

    pub fn fake(name: &str, bytes: Vec<u8>) -> Self {
        Self::new("file", name, "application/octet-stream", bytes)
    }

    /// Sanitizes client upload filename (H-29): last segment after `/` or `\`, no control chars or NUL,
    /// no leading dots or spaces, max 200 bytes, fallback `upload.bin`.
    pub fn safe_name(raw: &str) -> String {
        let last = raw.rsplit(|c| c == '/' || c == '\\').next().unwrap_or("");
        let cleaned: String = last
            .chars()
            .filter(|c| (*c as u32) >= 0x20 && *c != '\x7f' && *c != '\0')
            .collect();
        let trimmed = cleaned.trim_start_matches(|c| c == '.' || c == ' ').trim_end();
        if trimmed.is_empty() {
            return "upload.bin".to_string();
        }
        let mut truncated = String::new();
        for ch in trimmed.chars() {
            if truncated.len() + ch.len_utf8() > 200 {
                break;
            }
            truncated.push(ch);
        }
        if truncated.is_empty() {
            "upload.bin".to_string()
        } else {
            truncated
        }
    }

    /// Stored file extension is ALWAYS derived from server-side sniffed content, never client name or MIME (H-29).
    pub fn safe_extension(&self) -> &'static str {
        match self.sniffed_mime.as_str() {
            "image/png" => "png",
            "image/jpeg" => "jpg",
            "image/gif" => "gif",
            "image/webp" => "webp",
            "application/pdf" => "pdf",
            "application/zip" => "zip",
            "application/gzip" => "gz",
            "text/plain" => "txt",
            _ => "bin",
        }
    }

    pub fn sha256_hex(&self) -> String {
        sha256_hex(&self.bytes)
    }

    pub fn size(&self) -> usize {
        self.bytes.len()
    }

    pub fn validate(&self, max_bytes: usize, allowed_mimes: &[&str]) -> Result<(), String> {
        if self.bytes.len() > max_bytes {
            return Err(format!(
                "Upload '{}' exceeds max size of {} bytes",
                self.original_name, max_bytes
            ));
        }
        if !allowed_mimes.is_empty() && !allowed_mimes.iter().any(|m| *m == self.sniffed_mime) {
            return Err(format!(
                "Upload MIME type '{}' is not allowed",
                self.sniffed_mime
            ));
        }
        Ok(())
    }

    /// Stores the upload inside `dir` using a content-hash filename with a sniffed safe extension (H-29).
    pub fn store(&self, dir: impl AsRef<Path>) -> Result<PathBuf, std::io::Error> {
        fs::create_dir_all(dir.as_ref())?;
        let fname = format!("{}.{}", &self.sha256_hex()[..24], self.safe_extension());
        let dest = dir.as_ref().join(fname);
        fs::write(&dest, &self.bytes)?;
        Ok(dest)
    }
}

/// Server-side magic-byte MIME sniffing (H-29). Never trusts client Content-Type or filename extension.
pub fn sniff_mime(bytes: &[u8]) -> &'static str {
    if bytes.starts_with(b"\x89PNG\r\n\x1a\n") {
        return "image/png";
    }
    if bytes.starts_with(&[0xFF, 0xD8, 0xFF]) {
        return "image/jpeg";
    }
    if bytes.starts_with(b"GIF87a") || bytes.starts_with(b"GIF89a") {
        return "image/gif";
    }
    if bytes.len() >= 12 && &bytes[0..4] == b"RIFF" && &bytes[8..12] == b"WEBP" {
        return "image/webp";
    }
    if bytes.starts_with(b"%PDF-") {
        return "application/pdf";
    }
    if bytes.starts_with(&[0x50, 0x4B, 0x03, 0x04]) {
        return "application/zip";
    }
    if bytes.starts_with(&[0x1F, 0x8B]) {
        return "application/gzip";
    }
    // Never classify HTML/SVG/JS as active web content when storing uploads
    if !bytes.is_empty()
        && bytes.iter().take(512).all(|&b| b == b'\t' || b == b'\n' || b == b'\r' || (b >= 0x20 && b != 0x7f) || b >= 0x80)
        && std::str::from_utf8(bytes).is_ok()
    {
        return "text/plain";
    }
    "application/octet-stream"
}

#[derive(Debug, Clone)]
pub struct Request {
    pub method: String,
    pub raw_target: String,
    pub path: String,
    pub query_string: String,
    pub headers: BTreeMap<String, String>, // lowercased header names
    pub body: Vec<u8>,
    pub remote_addr: String,
    /// Also when a trusted proxy says so (`App` settles it before anything else sees the request)
    pub is_https: bool,
    /// The visitor's address: the peer's, or what a trusted proxy says it is. See `visitor()`
    pub visitor_ip: String,
    pub params: BTreeMap<String, String>,
    pub query: BTreeMap<String, String>,
    pub cookies: BTreeMap<String, String>,
    pub form: BTreeMap<String, String>,
    pub files: Vec<UploadedFile>,
    pub multipart_truncated: bool,
    pub user_id: Option<String>,
    pub user_email: Option<String>,
    pub user_roles: Vec<String>,
    pub(crate) contexts: Option<std::sync::Arc<crate::http::app::Contexts>>,
    /// The account chosen in Studio's Account Impersonation (only in development, for a request of this computer)
    pub(crate) acting_as: Option<String>,
    pub(crate) reads_errors: bool,
}

impl Request {
    /// Whether what went wrong may be told to who asks: in development, the developer at this computer. Everybody else gets
    /// what production gives, and the log has it. (`App` settles it before anything else sees the request.)
    pub fn may_read_errors(&self) -> bool {
        self.reads_errors
    }

    /// The id of the account that a developer acts as in Lyn Studio: an app that looks after its sessions by itself asks this
    /// first, so that Account Impersonation works in it. `None` in production, and for a visitor from elsewhere.
    pub fn acting_as(&self) -> Option<&str> {
        self.acting_as.as_deref()
    }

    pub fn new(method: impl Into<String>, target: impl Into<String>) -> Self {
        let raw_target = target.into();
        let (path_part, qs) = match raw_target.find('?') {
            Some(idx) => (&raw_target[..idx], &raw_target[idx + 1..]),
            None => (raw_target.as_str(), ""),
        };
        let query = parse_urlencoded(qs);
        Self {
            method: method.into().to_ascii_uppercase(),
            raw_target: raw_target.clone(),
            path: path_part.to_string(),
            query_string: qs.to_string(),
            headers: BTreeMap::new(),
            body: Vec::new(),
            remote_addr: "127.0.0.1".to_string(),
            is_https: false,
            visitor_ip: String::new(),
            params: BTreeMap::new(),
            query,
            cookies: BTreeMap::new(),
            form: BTreeMap::new(),
            files: Vec::new(),
            multipart_truncated: false,
            user_id: None,
            user_email: None,
            user_roles: Vec::new(),
            contexts: None,
            acting_as: None,
            reads_errors: false,
        }
    }

    pub fn set_header(&mut self, name: &str, value: impl Into<String>) {
        let lower = name.trim().to_ascii_lowercase();
        let val = value.into();
        if lower == "cookie" {
            for pair in val.split(';') {
                if let Some(eq) = pair.find('=') {
                    let k = pair[..eq].trim().to_string();
                    let v = pair[eq + 1..].trim().to_string();
                    if !k.is_empty() {
                        self.cookies.insert(k, v);
                    }
                }
            }
        }
        self.headers.insert(lower, val);
    }

    pub fn header(&self, name: &str) -> Option<&str> {
        self.headers.get(&name.to_ascii_lowercase()).map(String::as_str)
    }

    /// The value that the app's setup gives for a context, with `s.context()` or `s.server_context()`. The error is for the
    /// log: a name that the setup doesn't have, or a value of another type.
    pub fn context<T: crate::native::rt::FromJson>(&self, name: &str) -> Result<T, crate::http::RpcError> {
        let of = self.contexts.as_ref().and_then(|c| c.get(name)).ok_or_else(|| crate::http::RpcError::internal(format!("The setup gives no context {:?}", name)))?;
        let value = (of.1)(self);
        crate::http::app::note_context(name, &value);
        T::from_json(&value).map_err(|e| crate::http::RpcError::internal(format!("The context {:?} {}", name, e)))
    }

    pub fn cookie(&self, name: &str) -> Option<&str> {
        self.cookies.get(name).map(String::as_str)
    }

    pub fn query_param(&self, name: &str) -> Option<&str> {
        self.query.get(name).map(String::as_str)
    }

    pub fn param(&self, name: &str) -> Option<&str> {
        self.params.get(name).map(String::as_str)
    }

    pub fn is_safe_method(&self) -> bool {
        matches!(self.method.as_str(), "GET" | "HEAD" | "OPTIONS")
    }

    pub fn is_loopback(&self) -> bool {
        is_loopback_ip(&self.remote_addr)
    }

    pub fn client_ip<'a>(&'a self, trusted_proxies: &[String]) -> &'a str {
        client_ip_from_forwarded(&self.remote_addr, self.header("x-forwarded-for"), trusted_proxies)
    }

    /// The visitor's address, with the app's trusted proxies in mind.
    pub fn visitor(&self) -> &str {
        if self.visitor_ip.is_empty() { &self.remote_addr } else { &self.visitor_ip }
    }

    pub fn is_https_effective(&self, trusted_proxies: &[String]) -> bool {
        if self.is_https {
            return true;
        }
        if crate::http::security::is_trusted_proxy(&self.remote_addr, trusted_proxies) {
            if let Some(proto) = self.header("x-forwarded-proto") {
                return proto.trim().eq_ignore_ascii_case("https");
            }
        }
        false
    }

    pub fn content_type(&self) -> &str {
        self.header("content-type").unwrap_or("")
    }

    pub fn is_json(&self) -> bool {
        let ct = self.content_type().to_ascii_lowercase();
        ct.contains("application/json") || ct.contains("+json")
    }

    pub fn body_str(&self) -> String {
        String::from_utf8_lossy(&self.body).into_owned()
    }

    pub fn json(&self) -> Result<Json, JsonError> {
        let s = std::str::from_utf8(&self.body).map_err(|_| JsonError::InvalidUnicode(0))?;
        Json::parse(s)
    }

    /// True if browser headers indicate a cross-site request (H-07).
    pub fn is_cross_site(&self) -> bool {
        if let Some(sfs) = self.header("sec-fetch-site") {
            let trimmed = sfs.trim().to_ascii_lowercase();
            if trimmed == "cross-site" {
                return true;
            }
        }
        if let Some(origin) = self.header("origin") {
            let o = origin.trim();
            if o.eq_ignore_ascii_case("null") {
                return true;
            }
            if let Some(host) = self.header("host") {
                if let Some(idx) = o.find("://") {
                    let origin_host = o[idx + 3..].split('/').next().unwrap_or("");
                    if !origin_host.eq_ignore_ascii_case(host.trim()) {
                        return true;
                    }
                } else {
                    return true;
                }
            }
        }
        false
    }

    /// Parses `application/x-www-form-urlencoded` or `multipart/form-data` bodies with strict part/file limits (H-06).
    pub fn parse_body_fields(&mut self) {
        let ct = self.content_type().to_string();
        let lower = ct.to_ascii_lowercase();
        if lower.starts_with("application/x-www-form-urlencoded") {
            let text = self.body_str();
            for (k, v) in parse_urlencoded(&text) {
                if self.form.len() >= MAX_MULTIPART_PARTS {
                    self.multipart_truncated = true;
                    break;
                }
                self.form.insert(k, v);
            }
            return;
        }
        if lower.starts_with("multipart/form-data") {
            if let Some(boundary) = extract_boundary(&ct) {
                self.parse_multipart(&boundary);
            }
        }
    }

    fn parse_multipart(&mut self, boundary: &str) {
        let delim = format!("--{}", boundary).into_bytes();
        let body = self.body.clone();
        let mut pos = 0usize;
        let mut parts_seen = 0usize;

        while let Some(idx) = find_bytes(&body, &delim, pos) {
            let after = idx + delim.len();
            if after + 2 <= body.len() && &body[after..after + 2] == b"--" {
                break;
            }
            let part_start = if after + 2 <= body.len() && &body[after..after + 2] == b"\r\n" {
                after + 2
            } else if after < body.len() && body[after] == b'\n' {
                after + 1
            } else {
                after
            };
            let next_delim = find_bytes(&body, &delim, part_start).unwrap_or(body.len());
            let mut part = &body[part_start..next_delim];
            if part.ends_with(b"\r\n") {
                part = &part[..part.len() - 2];
            } else if part.ends_with(b"\n") {
                part = &part[..part.len() - 1];
            }

            parts_seen += 1;
            if parts_seen > MAX_MULTIPART_PARTS {
                self.multipart_truncated = true;
                break;
            }

            let header_end = find_bytes(part, b"\r\n\r\n", 0)
                .map(|p| (p, 4))
                .or_else(|| find_bytes(part, b"\n\n", 0).map(|p| (p, 2)));
            if let Some((hend, sep_len)) = header_end {
                let hdr_text = String::from_utf8_lossy(&part[..hend]);
                let payload = &part[hend + sep_len..];
                let mut name = String::new();
                let mut filename: Option<String> = None;
                let mut part_mime = "application/octet-stream".to_string();

                for line in hdr_text.lines() {
                    if let Some((hk, hv)) = line.split_once(':') {
                        let hk_lower = hk.trim().to_ascii_lowercase();
                        if hk_lower == "content-disposition" {
                            name = extract_cd_param(hv, "name").unwrap_or_default();
                            filename = extract_cd_param(hv, "filename");
                        } else if hk_lower == "content-type" {
                            part_mime = hv.trim().to_string();
                        }
                    }
                }

                if let Some(fname) = filename {
                    if self.files.len() < MAX_MULTIPART_FILES {
                        self.files.push(UploadedFile::new(name, fname, part_mime, payload.to_vec()));
                    } else {
                        self.multipart_truncated = true;
                    }
                } else if !name.is_empty() {
                    self.form.insert(name, String::from_utf8_lossy(payload).into_owned());
                }
            }

            pos = next_delim;
        }
    }
}

pub fn parse_urlencoded(qs: &str) -> BTreeMap<String, String> {
    let mut map = BTreeMap::new();
    for pair in qs.split('&') {
        if pair.is_empty() {
            continue;
        }
        let (rk, rv) = match pair.find('=') {
            Some(i) => (&pair[..i], &pair[i + 1..]),
            None => (pair, ""),
        };
        let k = percent_decode(&rk.replace('+', " ")).unwrap_or_else(|| rk.to_string());
        let v = percent_decode(&rv.replace('+', " ")).unwrap_or_else(|| rv.to_string());
        map.insert(k, v);
    }
    map
}

fn extract_boundary(ct: &str) -> Option<String> {
    for part in ct.split(';').skip(1) {
        let p = part.trim();
        if let Some(rest) = p.strip_prefix("boundary=").or_else(|| p.strip_prefix("BOUNDARY=")) {
            return Some(rest.trim_matches('"').to_string());
        }
    }
    None
}

/// A value of `form-data; name="photo"; filename="a;b.txt"`: a `;` in quotes is part of it.
fn extract_cd_param(header: &str, key: &str) -> Option<String> {
    let mut rest = header;
    loop {
        let (name, after) = rest.split_at(rest.find([';', '='])?);
        let found = name.trim().eq_ignore_ascii_case(key);
        rest = &after[1..];
        if after.starts_with(';') {
            continue;
        }
        let mut value = String::new();
        rest = rest.trim_start();
        if let Some(quoted) = rest.strip_prefix('"') {
            let mut chars = quoted.char_indices().peekable();
            let mut end = quoted.len();
            while let Some((i, c)) = chars.next() {
                match c {
                    '"' => {
                        end = i + 1;
                        break;
                    }
                    // (only this one: some browsers send the \ of a name as it is)
                    '\\' if chars.peek().is_some_and(|n| n.1 == '"') => value.extend(chars.next().map(|n| n.1)),
                    _ => value.push(c),
                }
            }
            rest = &quoted[end..];
        } else {
            value.push_str(rest.split(';').next().unwrap_or("").trim());
        }
        if found {
            return Some(value);
        }
        let Some(next) = rest.find(';') else { return None };
        rest = &rest[next + 1..];
    }
}

fn find_bytes(haystack: &[u8], needle: &[u8], start: usize) -> Option<usize> {
    if needle.is_empty() || start + needle.len() > haystack.len() {
        return None;
    }
    haystack[start..]
        .windows(needle.len())
        .position(|w| w == needle)
        .map(|p| start + p)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn upload_names_and_mime_sniffing_are_hardened() {
        assert_eq!(UploadedFile::safe_name("../../.htaccess"), "htaccess");
        assert_eq!(UploadedFile::safe_name("..\\..\\evil\x00.php"), "evil.php");
        assert_eq!(UploadedFile::safe_name("..."), "upload.bin");
        let png = UploadedFile::new("avatar", "shell.php", "image/png", b"\x89PNG\r\n\x1a\n1234".to_vec());
        assert_eq!(png.sniffed_mime, "image/png");
        assert_eq!(png.safe_extension(), "png");
        let html_fake = UploadedFile::new("doc", "xss.html", "image/png", b"<html><script>alert(1)</script></html>".to_vec());
        assert_eq!(html_fake.safe_extension(), "txt");
    }

    #[test]
    fn multipart_parts_are_bounded() {
        let mut body = String::new();
        for i in 0..1050 {
            body.push_str(&format!(
                "--B\r\nContent-Disposition: form-data; name=\"f{}\"\r\n\r\nv{}\r\n",
                i, i
            ));
        }
        body.push_str("--B--\r\n");
        let mut req = Request::new("POST", "/upload");
        req.set_header("Content-Type", "multipart/form-data; boundary=B");
        req.body = body.into_bytes();
        req.parse_body_fields();
        assert!(req.multipart_truncated);
        assert!(req.form.len() <= MAX_MULTIPART_PARTS);
    }

    /// What an upload is follows from its bytes, and so does its name on the disk.
    #[test]
    fn what_a_file_is_and_where_it_goes() {
        let kinds: [(&[u8], &str, &str); 11] = [
            (b"\x89PNG\r\n\x1a\n", "image/png", "png"),
            (b"\xff\xd8\xff\xe0", "image/jpeg", "jpg"),
            (b"GIF89a..", "image/gif", "gif"),
            (b"RIFF\0\0\0\0WEBPVP8 ", "image/webp", "webp"),
            (b"%PDF-1.7", "application/pdf", "pdf"),
            (b"PK\x03\x04", "application/zip", "zip"),
            (b"\x1f\x8b\x08", "application/gzip", "gz"),
            ("Grüße 🫖\n".as_bytes(), "text/plain", "txt"),
            (b"a\0b", "application/octet-stream", "bin"),
            (b"\xff\xfe", "application/octet-stream", "bin"),
            (b"", "application/octet-stream", "bin"),
        ];
        let temp = crate::temp::Temp::new("lyn_uploads");
        for (bytes, mime, ext) in kinds {
            let f = UploadedFile::fake("../x.php", bytes.to_vec());
            assert_eq!((f.sniffed_mime.as_str(), f.safe_extension(), f.size(), f.original_name.as_str()), (mime, ext, bytes.len(), "x.php"));
            let at = f.store(temp.join("in here")).unwrap();
            assert_eq!(at, temp.join("in here").join(format!("{}.{}", &sha256_hex(bytes)[..24], ext)));
            assert_eq!(fs::read(&at).unwrap(), bytes);
        }
        let f = UploadedFile::fake("list.csv", b"a,b".to_vec());
        assert!(f.validate(3, &[]).is_ok() && f.validate(3, &["text/plain"]).is_ok());
        assert_eq!(f.validate(2, &[]).unwrap_err(), "Upload 'list.csv' exceeds max size of 2 bytes");
        assert_eq!(f.validate(3, &["image/png"]).unwrap_err(), "Upload MIME type 'text/plain' is not allowed");
        assert_eq!(UploadedFile::safe_name(&"é".repeat(300)), "é".repeat(100), "cut between two characters");
    }

    #[test]
    fn forms_and_files_of_a_body() {
        let form = |kind: &str, body: String| {
            let mut r = Request::new("POST", "/");
            r.set_header("Content-Type", kind);
            r.body = body.into_bytes();
            r.parse_body_fields();
            r
        };
        let r = form("application/x-www-form-urlencoded", "a=1&b=%C3%A9+x&c&=7&&d=%zz&e=1%3D2&a=3".into());
        assert_eq!(r.form.iter().map(|(k, v)| (k.as_str(), v.as_str())).collect::<Vec<_>>(), [("", "7"), ("a", "3"), ("b", "é x"), ("c", ""), ("d", "%zz"), ("e", "1=2")]);
        let r = form("application/x-www-form-urlencoded", (0..1001).map(|i| format!("f{i}=1")).collect::<Vec<_>>().join("&"));
        assert_eq!((r.form.len(), r.multipart_truncated), (MAX_MULTIPART_PARTS, true));

        // Lines that end with a line feed alone, a boundary in quotes, a path of Windows, an empty line at the end of a file
        let body = "--x y\nContent-Disposition: form-data; name=\"note\"\n\nGrüße\n--x y\nContent-Type: text/html\nContent-Disposition: form-data; name=\"f\"; filename=\"C:\\a\\é.txt\"\n\n<b>\r\n\n--x y\nX: y\n\nwithout a name\n--x y--\nafter";
        let r = form("multipart/form-data; boundary=\"x y\"", body.into());
        assert_eq!((r.form.len(), r.form["note"].as_str(), r.files.len(), r.multipart_truncated), (1, "Grüße", 1, false));
        let f = &r.files[0];
        assert_eq!((f.field_name.as_str(), f.original_name.as_str(), f.client_mime.as_str(), f.sniffed_mime.as_str(), f.bytes.as_slice()), ("f", "é.txt", "text/html", "text/plain", &b"<b>\r\n"[..]));
        let file = "--B\r\nContent-Disposition: form-data; name=\"f\"; filename=\"a\"\r\n\r\nx\r\n";
        let r = form("multipart/form-data; BOUNDARY=B", file.repeat(101) + "--B--");
        assert_eq!((r.files.len(), r.multipart_truncated), (MAX_MULTIPART_FILES, true));
        // One that ends too soon has what came, and one that says no boundary nothing
        assert_eq!((form("multipart/form-data; boundary=B", file.into()).files[0].bytes.as_slice(), form("multipart/form-data", file.into()).files.len()), (&b"x"[..], 0));
    }

    #[test]
    fn who_sends_a_request() {
        let mut r = Request::new("GET", "/tea?a=1");
        r.params.insert("id".into(), "7".into());
        r.remote_addr = "127.0.0.1".into();
        assert_eq!((r.param("id"), r.param("a"), r.query_param("a"), r.is_loopback(), r.is_https_effective(&[])), (Some("7"), None, Some("1"), true, false));
        r.set_header("X-Forwarded-Proto", "https");
        assert_eq!((r.is_https_effective(&[]), r.is_https_effective(&["127.0.0.1".into()])), (false, true), "only a proxy that is trusted says so");
        r.is_https = true;
        assert!(r.is_https_effective(&[]));

        let host = ("Host", "app.test:8080");
        let of_another = |headers: &[(&str, &str)]| {
            let mut r = Request::new("POST", "/");
            for (k, v) in headers {
                r.set_header(*k, *v);
            }
            r.is_cross_site()
        };
        for mine in [&[host][..], &[host, ("Origin", "http://APP.test:8080")], &[host, ("Sec-Fetch-Site", "same-origin")]] {
            assert!(!of_another(mine), "{mine:?}");
        }
        for other in [("Origin", "https://evil.example"), ("Origin", "http://app.test"), ("Origin", "null"), ("Origin", "app.test:8080"), ("Sec-Fetch-Site", " Cross-Site ")] {
            assert!(of_another(&[host, other]), "{other:?}");
        }
    }

    #[test]
    fn names_of_uploads() {
        let of = |h: &str| (extract_cd_param(h, "name"), extract_cd_param(h, "filename"));
        for (header, name, file) in [
            (r#"form-data; name="photo"; filename="a;b.txt""#, Some("photo"), Some("a;b.txt")),
            (r#"form-data; name="a; filename=x"; filename="b""#, Some("a; filename=x"), Some("b")),
            (r#"form-data; Name=photo ; filename=b.txt"#, Some("photo"), Some("b.txt")),
            (r#"form-data; name="a\"b"; filename="C:\x\y.txt""#, Some("a\"b"), Some("C:\\x\\y.txt")),
            (r#"form-data; filename*=UTF-8''x; name="""#, Some(""), None),
            (r#"form-data; name="open"#, Some("open"), None),
            ("form-data", None, None),
            ("form-data; name", None, None),
            ("", None, None),
        ] {
            assert_eq!(of(header), (name.map(str::to_string), file.map(str::to_string)), "{header}");
        }
        assert_eq!(of(&format!("form-data; filename=\"{}\"", ";".repeat(400_000))).1.map(|n| n.len()), Some(400_000));
    }
}
