//! File Storage Abstraction: `MemoryDisk`, path- & symlink-hardened `LocalDisk` (with HMAC
//! purpose-bound expiring signed URLs), and pure-Rust **AWS SigV4 `S3Disk`** (S3, Cloudflare R2, MinIO).
//!
//! Security hardening:
//! - H-03 / H-17: Signed temporary URLs require >= 32 byte secret and carry purpose `"lyn-storage-url"`.
//! - H-30: Rejects `..`, `\`, `?`, `#`, NUL, control chars, absolute paths, and symlink escapes outside root;
//!   private files written `0600` in `0700` dirs.
//! - H-31: S3 keys are percent-encoded per path segment and dispatched via hardened `OutboundClient` (no redirects).

use std::collections::BTreeMap;
use std::fs;
use std::path::{Path, PathBuf};
use std::sync::{Arc, RwLock};

use crate::crypto::{base64url_encode, ct_eq, hex_encode, hmac_sha256, sha256_hex};
use crate::http::middleware::{in_secs, now_unix};
use crate::http::outbound::{OutboundClient, OutboundRequest, OutboundResponse};
use crate::http::security::{path_within_root, percent_encode_segment, require_secret};
use crate::sync::Held;

pub const STORAGE_URL_PURPOSE: &str = "lyn-storage-url";

pub trait Disk: Send + Sync {
    fn put(&self, key: &str, data: &[u8]) -> Result<(), String>;
    fn get(&self, key: &str) -> Result<Option<Vec<u8>>, String>;
    fn exists(&self, key: &str) -> bool;
    fn delete(&self, key: &str) -> Result<bool, String>;
    fn list(&self, prefix: &str) -> Result<Vec<String>, String>;
}

/// Validates a storage object key against traversal, backslashes, query/fragment injection, and control chars (H-30).
pub fn validate_storage_key(key: &str) -> Result<String, String> {
    if key.is_empty()
        || key.starts_with('/')
        || key.contains('\\')
        || key.contains('?')
        || key.contains('#')
        || key.bytes().any(|b| b < 0x20 || b == 0x7f)
    {
        return Err(format!("Invalid storage key '{}'", key));
    }
    let mut clean_segs = Vec::new();
    for seg in key.split('/') {
        if seg.is_empty() || seg == "." || seg == ".." {
            return Err(format!("Invalid path segment in storage key '{}'", key));
        }
        clean_segs.push(seg);
    }
    Ok(clean_segs.join("/"))
}

#[derive(Clone, Default)]
pub struct MemoryDisk {
    files: Arc<RwLock<BTreeMap<String, Vec<u8>>>>,
}

impl MemoryDisk {
    pub fn new() -> Self {
        Self::default()
    }
}

impl Disk for MemoryDisk {
    fn put(&self, key: &str, data: &[u8]) -> Result<(), String> {
        let clean = validate_storage_key(key)?;
        self.files.write().held().insert(clean, data.to_vec());
        Ok(())
    }

    fn get(&self, key: &str) -> Result<Option<Vec<u8>>, String> {
        let clean = validate_storage_key(key)?;
        Ok(self.files.read().held().get(&clean).cloned())
    }

    fn exists(&self, key: &str) -> bool {
        validate_storage_key(key)
            .map(|c| self.files.read().held().contains_key(&c))
            .unwrap_or(false)
    }

    fn delete(&self, key: &str) -> Result<bool, String> {
        let clean = validate_storage_key(key)?;
        Ok(self.files.write().held().remove(&clean).is_some())
    }

    fn list(&self, prefix: &str) -> Result<Vec<String>, String> {
        Ok(self
            .files
            .read()
            .held()
            .keys()
            .filter(|k| k.starts_with(prefix))
            .cloned()
            .collect())
    }
}

/// Path- and symlink-hardened local filesystem disk with HMAC signed expiring temporary URLs (H-30).
#[derive(Clone)]
pub struct LocalDisk {
    root: PathBuf,
    signing_secret: Option<String>,
    pub private_permissions: bool,
}

impl LocalDisk {
    pub fn new(root: impl Into<PathBuf>, signing_secret: Option<String>) -> Result<Self, String> {
        let root = root.into();
        if let Some(s) = &signing_secret {
            require_secret(s)?;
        }
        fs::create_dir_all(&root).map_err(|e| format!("Cannot create storage root: {}", e))?;
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            let _ = fs::set_permissions(&root, fs::Permissions::from_mode(0o700));
        }
        Ok(Self {
            root,
            signing_secret,
            private_permissions: true,
        })
    }

    fn resolve(&self, key: &str) -> Result<PathBuf, String> {
        let clean = validate_storage_key(key)?;
        let full = self.root.join(&clean);
        // H-30: Refuse any path whose resolved target OR nearest existing ancestor escapes `self.root`!
        if !path_within_root(&self.root, &full) {
            return Err(format!("Storage key '{}' escapes root via symlink", key));
        }
        Ok(full)
    }

    /// Generates an HMAC-SHA256 signed expiring URL carrying explicit purpose `STORAGE_URL_PURPOSE` (H-17, H-30).
    pub fn temporary_url(&self, base_url: &str, key: &str, ttl_secs: u64) -> Result<String, String> {
        let secret = self
            .signing_secret
            .as_deref()
            .ok_or_else(|| "LocalDisk signing_secret not configured".to_string())?;
        require_secret(secret)?;
        let clean = validate_storage_key(key)?;
        let expires = in_secs(ttl_secs);
        let msg = format!("{}:GET:{}:{}", STORAGE_URL_PURPOSE, clean, expires);
        let sig = base64url_encode(&hmac_sha256(secret.as_bytes(), msg.as_bytes()));
        let encoded_key: String = clean
            .split('/')
            .map(percent_encode_segment)
            .collect::<Vec<_>>()
            .join("/");
        Ok(format!(
            "{}/{}?expires={}&signature={}",
            base_url.trim_end_matches('/'),
            encoded_key,
            expires,
            sig
        ))
    }

    pub fn verify_temporary_url(&self, key: &str, expires: u64, signature: &str) -> Result<(), String> {
        let secret = self
            .signing_secret
            .as_deref()
            .ok_or_else(|| "LocalDisk signing_secret not configured".to_string())?;
        require_secret(secret)?;
        let clean = validate_storage_key(key)?;
        if now_unix() > expires {
            return Err("Signed storage URL has expired".to_string());
        }
        let msg = format!("{}:GET:{}:{}", STORAGE_URL_PURPOSE, clean, expires);
        let expected = base64url_encode(&hmac_sha256(secret.as_bytes(), msg.as_bytes()));
        if !ct_eq(expected.as_bytes(), signature.as_bytes()) {
            return Err("Invalid storage URL signature".to_string());
        }
        Ok(())
    }
}

impl Disk for LocalDisk {
    fn put(&self, key: &str, data: &[u8]) -> Result<(), String> {
        let full = self.resolve(key)?;
        if let Some(parent) = full.parent() {
            fs::create_dir_all(parent).map_err(|e| e.to_string())?;
            if !path_within_root(&self.root, parent) {
                return Err("Storage parent escapes root".to_string());
            }
        }
        fs::write(&full, data).map_err(|e| e.to_string())?;
        #[cfg(unix)]
        if self.private_permissions {
            use std::os::unix::fs::PermissionsExt;
            let _ = fs::set_permissions(&full, fs::Permissions::from_mode(0o600));
        }
        Ok(())
    }

    fn get(&self, key: &str) -> Result<Option<Vec<u8>>, String> {
        let full = self.resolve(key)?;
        if !full.is_file() {
            return Ok(None);
        }
        fs::read(&full).map(Some).map_err(|e| e.to_string())
    }

    fn exists(&self, key: &str) -> bool {
        self.resolve(key).map(|p| p.is_file()).unwrap_or(false)
    }

    fn delete(&self, key: &str) -> Result<bool, String> {
        let full = self.resolve(key)?;
        if !full.is_file() {
            return Ok(false);
        }
        fs::remove_file(&full).map_err(|e| e.to_string())?;
        Ok(true)
    }

    fn list(&self, prefix: &str) -> Result<Vec<String>, String> {
        let mut out = Vec::new();
        walk_files(&self.root, &self.root, prefix, &mut out);
        out.sort();
        Ok(out)
    }
}

fn walk_files(root: &Path, dir: &Path, prefix: &str, out: &mut Vec<String>) {
    let Ok(rd) = fs::read_dir(dir) else { return };
    for entry in rd.flatten() {
        let p = entry.path();
        if !path_within_root(root, &p) {
            continue;
        }
        if p.is_dir() {
            walk_files(root, &p, prefix, out);
        } else if p.is_file() {
            if let Ok(rel) = p.strip_prefix(root) {
                let s = rel.to_string_lossy().replace('\\', "/");
                if s.starts_with(prefix) {
                    out.push(s);
                }
            }
        }
    }
}

/// Pure-Rust AWS Signature Version 4 (`S3Disk`) supporting Amazon S3, Cloudflare R2, and MinIO.
#[derive(Clone)]
pub struct S3Disk {
    pub endpoint: String,
    pub bucket: String,
    pub region: String,
    pub access_key: String,
    pub secret_key: String,
    /// For keys that end after a while (AWS STS)
    pub session_token: Option<String>,
    pub client: OutboundClient,
}

/// How large a file of S3 may be to be read: it is in memory as a whole.
const S3_MAX_FILE: usize = 256 * 1024 * 1024;

impl S3Disk {
    pub fn new(
        endpoint: impl Into<String>,
        bucket: impl Into<String>,
        region: impl Into<String>,
        access_key: impl Into<String>,
        secret_key: impl Into<String>,
    ) -> Self {
        let mut client = OutboundClient::new();
        client.max_response_bytes = S3_MAX_FILE;
        Self {
            endpoint: endpoint.into().trim_end_matches('/').to_string(),
            bucket: bucket.into(),
            region: region.into(),
            access_key: access_key.into(),
            secret_key: secret_key.into(),
            session_token: None,
            client,
        }
    }

    pub fn with_client(mut self, client: OutboundClient) -> Self {
        self.client = client;
        self
    }

    /// Encodes an S3 key segment-by-segment (H-31: prevents SSRF path/query injection).
    pub fn canonical_uri(&self, key: &str) -> Result<String, String> {
        let clean = validate_storage_key(key)?;
        let encoded_key = clean
            .split('/')
            .map(percent_encode_segment)
            .collect::<Vec<_>>()
            .join("/");
        Ok(format!("/{}/{}", percent_encode_segment(&self.bucket), encoded_key))
    }

    /// The server as the `Host` header names it: without the port that goes without saying.
    fn host(&self) -> &str {
        let (scheme, rest) = self.endpoint.split_once("://").unwrap_or(("", &self.endpoint));
        let host = rest.split('/').next().unwrap_or("");
        let usual = if scheme.eq_ignore_ascii_case("https") { ":443" } else { ":80" };
        host.strip_suffix(usual).unwrap_or(host)
    }

    /// What the server's address has before the bucket (`https://host/minio`): the server sees it in the path, so it is
    /// signed too.
    fn base(&self) -> &str {
        let rest = self.endpoint.split_once("://").map_or(self.endpoint.as_str(), |e| e.1);
        rest.find('/').map_or("", |i| &rest[i..])
    }

    fn signature(&self, amz_date: &str, scope: &str, canonical_request: &str) -> String {
        let to_sign = format!("AWS4-HMAC-SHA256\n{}\n{}\n{}", amz_date, scope, sha256_hex(canonical_request.as_bytes()));
        let mut key = hmac_sha256(format!("AWS4{}", self.secret_key).as_bytes(), amz_date.get(..8).unwrap_or("").as_bytes());
        for part in [self.region.as_str(), "s3", "aws4_request"] {
            key = hmac_sha256(&key, part.as_bytes());
        }
        hex_encode(&hmac_sha256(&key, to_sign.as_bytes()))
    }

    /// Computes AWS SigV4 Authorization & `x-amz-*` headers for a request.
    pub fn sign_headers(
        &self,
        method: &str,
        canonical_uri: &str,
        query: &str,
        payload: &[u8],
        amz_date: &str, // e.g. "20261217T120000Z"
    ) -> Vec<(String, String)> {
        let payload_hash = sha256_hex(payload);
        let mut signed = vec![("host", self.host()), ("x-amz-content-sha256", payload_hash.as_str()), ("x-amz-date", amz_date)];
        if let Some(t) = &self.session_token {
            signed.push(("x-amz-security-token", t.as_str()));
        }
        let names = signed.iter().map(|h| h.0).collect::<Vec<_>>().join(";");
        let lines: String = signed.iter().map(|h| format!("{}:{}\n", h.0, h.1)).collect();
        let scope = format!("{}/{}/s3/aws4_request", amz_date.get(..8).unwrap_or(""), self.region);
        let canonical_request = format!("{}\n{}{}\n{}\n{}\n{}\n{}", method, self.base(), canonical_uri, query, lines, names, payload_hash);
        let signature = self.signature(amz_date, &scope, &canonical_request);
        let auth = format!("AWS4-HMAC-SHA256 Credential={}/{}, SignedHeaders={}, Signature={}", self.access_key, scope, names, signature);
        let mut out: Vec<(String, String)> = signed[1..].iter().map(|h| (h.0.to_string(), h.1.to_string())).collect();
        out.push(("Authorization".to_string(), auth));
        out
    }

    /// A link to read a file without keys, for `ttl_secs` (seven days at most).
    pub fn temporary_url(&self, key: &str, ttl_secs: u64) -> Result<String, String> {
        self.presigned(key, ttl_secs, &amz_date(now_unix()))
    }

    fn presigned(&self, key: &str, ttl_secs: u64, amz_date: &str) -> Result<String, String> {
        if !(1..=604_800).contains(&ttl_secs) {
            return Err("A link to S3 can last from a second to seven days".into());
        }
        let uri = self.canonical_uri(key)?;
        let scope = format!("{}/{}/s3/aws4_request", amz_date.get(..8).unwrap_or(""), self.region);
        let mut query = vec![
            ("X-Amz-Algorithm", "AWS4-HMAC-SHA256".to_string()),
            ("X-Amz-Credential", format!("{}/{}", self.access_key, scope)),
            ("X-Amz-Date", amz_date.to_string()),
            ("X-Amz-Expires", ttl_secs.to_string()),
        ];
        query.extend(self.session_token.iter().map(|t| ("X-Amz-Security-Token", t.clone())));
        query.push(("X-Amz-SignedHeaders", "host".to_string()));
        let query = canonical_query(&query);
        let request = format!("GET\n{}{}\n{}\nhost:{}\n\nhost\nUNSIGNED-PAYLOAD", self.base(), uri, query, self.host());
        Ok(format!("{}{}?{}&X-Amz-Signature={}", self.endpoint, uri, query, self.signature(amz_date, &scope, &request)))
    }

    fn send(&self, method: &str, uri: &str, query: &str, body: &[u8], amz_date: &str) -> Result<OutboundResponse, String> {
        let url = format!("{}{}{}{}", self.endpoint, uri, if query.is_empty() { "" } else { "?" }, query);
        let mut req = OutboundRequest::new(method, url).timeout_ms(30_000).body(body.to_vec());
        for (k, v) in self.sign_headers(method, uri, query, body, amz_date) {
            req = req.header(k, v);
        }
        self.client.send(&req)
    }

    pub fn put_object(&self, key: &str, data: &[u8], amz_date: &str) -> Result<(), String> {
        match self.send("PUT", &self.canonical_uri(key)?, "", data, amz_date)? {
            r if matches!(r.status, 200 | 201) => Ok(()),
            r => Err(refused("PUT", &r)),
        }
    }

    pub fn get_object(&self, key: &str, amz_date: &str) -> Result<Option<Vec<u8>>, String> {
        match self.send("GET", &self.canonical_uri(key)?, "", b"", amz_date)? {
            r if r.status == 200 => Ok(Some(r.body)),
            r if r.status == 404 => Ok(None),
            r => Err(refused("GET", &r)),
        }
    }

    fn there(&self, key: &str) -> Result<bool, String> {
        match self.send("HEAD", &self.canonical_uri(key)?, "", b"", &amz_date(now_unix()))? {
            r if r.status == 200 => Ok(true),
            r if r.status == 404 => Ok(false),
            r => Err(refused("HEAD", &r)),
        }
    }
}

impl Disk for S3Disk {
    fn put(&self, key: &str, data: &[u8]) -> Result<(), String> {
        self.put_object(key, data, &amz_date(now_unix()))
    }

    fn get(&self, key: &str) -> Result<Option<Vec<u8>>, String> {
        self.get_object(key, &amz_date(now_unix()))
    }

    /// Also `false` when the server doesn't answer.
    fn exists(&self, key: &str) -> bool {
        self.there(key).unwrap_or(false)
    }

    fn delete(&self, key: &str) -> Result<bool, String> {
        if !self.there(key)? {
            return Ok(false); // (S3 itself doesn't say whether there was one)
        }
        match self.send("DELETE", &self.canonical_uri(key)?, "", b"", &amz_date(now_unix()))? {
            r if matches!(r.status, 200 | 204 | 404) => Ok(r.status != 404),
            r => Err(refused("DELETE", &r)),
        }
    }

    fn list(&self, prefix: &str) -> Result<Vec<String>, String> {
        let uri = format!("/{}", percent_encode_segment(&self.bucket));
        let (mut out, mut more) = (Vec::new(), None::<String>);
        for _ in 0..1000 {
            let mut query = Vec::new();
            query.extend(more.take().map(|t| ("continuation-token", t)));
            query.extend([("list-type", "2".to_string()), ("prefix", prefix.to_string())]);
            let r = self.send("GET", &uri, &canonical_query(&query), b"", &amz_date(now_unix()))?;
            if r.status != 200 {
                return Err(refused("LIST", &r));
            }
            let xml = r.body_string();
            out.extend(xml_texts(&xml, "Key"));
            more = xml_texts(&xml, "NextContinuationToken").pop().filter(|t| !t.is_empty());
            if more.is_none() {
                return Ok(out);
            }
        }
        Err("S3 LIST: there are more than a million files".into())
    }
}

/// What S3 said no with: its code, such as `AccessDenied`.
fn refused(what: &str, r: &OutboundResponse) -> String {
    let code = xml_texts(&r.body_string(), "Code").pop().filter(|c| c.len() < 80 && c.chars().all(|c| c.is_ascii_alphanumeric()));
    format!("S3 {} failed with HTTP {}{}", what, r.status, code.map_or(String::new(), |c| format!(" ({})", c)))
}

/// The texts of all `<tag>`s.
fn xml_texts(xml: &str, tag: &str) -> Vec<String> {
    let (open, close) = (format!("<{}>", tag), format!("</{}>", tag));
    let inside = xml.split(&open).skip(1).filter_map(|p| p.split_once(&close).map(|(t, _)| t));
    inside.map(|t| t.replace("&lt;", "<").replace("&gt;", ">").replace("&quot;", "\"").replace("&apos;", "'").replace("&#39;", "'").replace("&#34;", "\"").replace("&amp;", "&")).collect()
}

/// A query as S3 signs it. `pairs` are in order of their names.
fn canonical_query(pairs: &[(&str, String)]) -> String {
    pairs.iter().map(|(k, v)| format!("{}={}", percent_encode_segment(k), percent_encode_segment(v))).collect::<Vec<_>>().join("&")
}

/// A time as S3 has it: `20261218T093000Z`.
pub fn amz_date(unix_secs: u64) -> String {
    let (days, secs) = ((unix_secs / 86_400) as i64, unix_secs % 86_400);
    let (y, m, d) = crate::dates::civil_from_days(days);
    format!("{:04}{:02}{:02}T{:02}{:02}{:02}Z", y, m, d, secs / 3600, secs / 60 % 60, secs % 60)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::http::outbound::OutboundResponse;

    #[test]
    fn local_disk_blocks_traversal_symlinks_and_signs_urls() {
        let (temp, elsewhere) = (crate::temp::Temp::new("lyn_storage_test"), crate::temp::Temp::new("lyn_storage_outside"));
        let tmp = temp.join("files");
        let secret = "0123456789abcdef0123456789abcdef".to_string();
        let disk = LocalDisk::new(&tmp, Some(secret)).unwrap();

        assert!(disk.put("../escape.txt", b"no").is_err());
        assert!(disk.put("a\\b.txt", b"no").is_err());
        disk.put("docs/readme.txt", b"hello").unwrap();
        assert_eq!(disk.get("docs/readme.txt").unwrap().as_deref(), Some(&b"hello"[..]));

        let url = disk.temporary_url("https://app.test/files", "docs/readme.txt", 300).unwrap();
        let exp: u64 = url.split("expires=").nth(1).unwrap().split('&').next().unwrap().parse().unwrap();
        let sig = url.split("signature=").nth(1).unwrap();
        assert!(disk.verify_temporary_url("docs/readme.txt", exp, sig).is_ok());
        assert!(disk.verify_temporary_url("docs/other.txt", exp, sig).is_err());

        #[cfg(unix)]
        {
            let outside = elsewhere.join("secret.txt");
            fs::write(&outside, b"secret").unwrap();
            std::os::unix::fs::symlink(&outside, tmp.join("evil_link.txt")).unwrap();
            assert!(disk.get("evil_link.txt").is_err());
        }
    }

    #[test]
    fn s3_sigv4_signs_and_encodes_segments() {
        let mock = OutboundClient::with_mock(|req| {
            assert!(req.headers.iter().any(|(k, v)| k == "Authorization" && v.starts_with("AWS4-HMAC-SHA256 ")));
            Ok(OutboundResponse {
                status: 200,
                headers: vec![],
                body: b"ok".to_vec(),
            })
        });
        let s3 = S3Disk::new("https://s3.us-east-1.amazonaws.com", "my-bucket", "us-east-1", "AKIA", "SECRET").with_client(mock);
        assert!(s3.put_object("uploads/hello world.txt", b"data", "20261217T120000Z").is_ok());
        assert!(s3.canonical_uri("a/../b").is_err());
    }

    /// (the signatures themselves are checked by the server in tests/tls_server.mjs, which works them out by itself)
    #[test]
    fn s3_hosts_dates_and_answers() {
        let s3 = |e: &str| S3Disk::new(e, "b", "us-east-1", "AKIA", "SECRET");
        assert_eq!(s3("https://s3.test:443/").host(), "s3.test");
        assert_eq!(s3("http://127.0.0.1:9000").host(), "127.0.0.1:9000");
        assert_eq!(amz_date(1_797_537_598), "20261217T195958Z");
        assert!(s3("https://s3.test").temporary_url("a", 604_801).is_err());
        assert_eq!(xml_texts("<a><Key>x&amp;lt;</Key><Key>y</Key></a>", "Key"), ["x&lt;", "y"]);
        let no = OutboundResponse { status: 403, headers: vec![], body: b"<Error><Code>AccessDenied</Code></Error>".to_vec() };
        assert_eq!(refused("GET", &no), "S3 GET failed with HTTP 403 (AccessDenied)");
    }

    /// The same of a disk in memory and of one with files.
    #[test]
    fn what_a_disk_does() {
        let temp = crate::temp::Temp::new("lyn_disks");
        let files = LocalDisk::new(temp.join("files"), None).unwrap();
        let tea = "a/日 🫖.txt";
        for disk in [&MemoryDisk::new() as &dyn Disk, &files] {
            assert!(disk.list("").unwrap().is_empty());
            for key in [tea, "a/b/c.txt", "z.txt"] {
                disk.put(key, key.as_bytes()).unwrap();
            }
            disk.put("z.txt", b"").unwrap();
            assert_eq!((disk.list("").unwrap(), disk.list("a/").unwrap().len()), (vec!["a/b/c.txt".to_string(), tea.into(), "z.txt".into()], 2));
            assert_eq!((disk.get("z.txt").unwrap(), disk.get("a").unwrap(), disk.get("gone").unwrap()), (Some(vec![]), None, None));
            assert!(disk.exists("a/b/c.txt") && !disk.exists("a") && !disk.exists("../z.txt"));
            assert_eq!((disk.delete("a/b/c.txt").unwrap(), disk.delete("a/b/c.txt").unwrap(), disk.delete("a").unwrap()), (true, false, false));
            for bad in ["", "/etc/passwd", "a/../z.txt", "./z.txt", "a//b", "a/", "a\\b", "a?b", "a#b", "a\nb", "a\0b"] {
                assert!(disk.put(bad, b"x").is_err() && disk.get(bad).is_err() && disk.delete(bad).is_err() && !disk.exists(bad), "{bad:?}");
            }
            assert_eq!(disk.list("").unwrap(), [tea, "z.txt"]);
        }
        // A link in it leads nowhere
        #[cfg(unix)]
        {
            let other = temp.join("elsewhere");
            fs::create_dir(&other).unwrap();
            fs::write(other.join("secret"), "x").unwrap();
            std::os::unix::fs::symlink(&other, temp.join("files/link")).unwrap();
            assert!(files.put("link/new", b"x").is_err() && files.delete("link/secret").is_err() && !files.exists("link/secret"));
            assert_eq!((files.list("").unwrap().len(), fs::read_dir(&other).unwrap().count()), (2, 1));
        }

        // A link for ever isn't over at once
        let signed = LocalDisk::new(temp.join("files"), Some("0123456789abcdef0123456789abcdef".into())).unwrap();
        let url = signed.temporary_url("/f/", tea, u64::MAX).unwrap();
        let sig = url.strip_prefix("/f/a/%E6%97%A5%20%F0%9F%AB%96.txt?expires=9223372036854775807&signature=").unwrap_or_else(|| panic!("{url}"));
        assert_eq!(signed.verify_temporary_url(tea, i64::MAX as u64, sig), Ok(()));
        assert_eq!(signed.verify_temporary_url(tea, 1, sig).unwrap_err(), "Signed storage URL has expired");
        assert_eq!(signed.verify_temporary_url(tea, i64::MAX as u64 - 1, sig).unwrap_err(), "Invalid storage URL signature");
        assert!(files.temporary_url("/f", tea, 60).is_err() && files.verify_temporary_url(tea, 1, sig).is_err() && LocalDisk::new(temp.join("x"), Some("short".into())).is_err());
    }

    /// The examples of AWS's own documentation ("Authenticating Requests: Using the Authorization Header" and "Using Query
    /// Parameters"), with the keys that are made up there.
    #[test]
    fn the_signatures_of_the_documentation() {
        let s3 = |endpoint: &str| S3Disk::new(endpoint, "examplebucket", "us-east-1", "AKIAIOSFODNN7EXAMPLE", "wJalrXUtnFEMI/K7MDENG/bPxRfiCYEXAMPLEKEY");
        let signed = |s: &S3Disk, uri: &str, query: &str| s.sign_headers("GET", uri, query, b"", "20130524T000000Z").pop().unwrap().1;
        let there = s3("https://examplebucket.s3.amazonaws.com");
        for (query, signature) in [("lifecycle=", "fea454ca298b7da1c68078a5d1bdbfbbe0d65c699e0f91ac7a200a0136783543"), ("max-keys=2&prefix=J", "34b48302e7b5fa45bde8084f4b7868a86f0a534bc59db6670ed5711ef69dc6f7")] {
            assert_eq!(signed(&there, "/", query), format!("AWS4-HMAC-SHA256 Credential=AKIAIOSFODNN7EXAMPLE/20130524/us-east-1/s3/aws4_request, SignedHeaders=host;x-amz-content-sha256;x-amz-date, Signature={signature}"));
        }
        // A link: the bucket is in the name there and in the path here, so what is signed is written out
        let query = "X-Amz-Algorithm=AWS4-HMAC-SHA256&X-Amz-Credential=AKIAIOSFODNN7EXAMPLE%2F20130524%2Fus-east-1%2Fs3%2Faws4_request&X-Amz-Date=20130524T000000Z&X-Amz-Expires=86400&X-Amz-SignedHeaders=host";
        let scope = "20130524/us-east-1/s3/aws4_request";
        let request = |path: &str, host: &str| format!("GET\n{path}\n{query}\nhost:{host}\n\nhost\nUNSIGNED-PAYLOAD");
        assert_eq!(there.signature("20130524T000000Z", scope, &request("/test.txt", "examplebucket.s3.amazonaws.com")), "aeeed9bbccd4d02ee5c0109b86d86835f995330da4c265957d157751f604d404");
        // A server that is below a path sees the path, and signs what it sees
        for (endpoint, path) in [("https://host.test/minio/", "/minio/examplebucket/a%20b.txt"), ("https://host.test", "/examplebucket/a%20b.txt"), ("https://host.test:443/a/b", "/a/b/examplebucket/a%20b.txt")] {
            let s = s3(endpoint);
            let link = s.presigned("a b.txt", 86400, "20130524T000000Z").unwrap();
            assert_eq!(link, format!("{}/examplebucket/a%20b.txt?{query}&X-Amz-Signature={}", endpoint.trim_end_matches('/'), s.signature("20130524T000000Z", scope, &request(path, "host.test"))));
            let plain = s3("https://host.test");
            assert_eq!(signed(&s, &s.canonical_uri("a b.txt").unwrap(), ""), signed(&plain, path, ""), "{endpoint}");
        }
    }
}
