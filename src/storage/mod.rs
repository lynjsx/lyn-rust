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
use crate::http::middleware::now_unix;
use crate::http::outbound::{OutboundClient, OutboundRequest};
use crate::http::security::{path_within_root, percent_encode_segment, require_secret};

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
        self.files.write().unwrap().insert(clean, data.to_vec());
        Ok(())
    }

    fn get(&self, key: &str) -> Result<Option<Vec<u8>>, String> {
        let clean = validate_storage_key(key)?;
        Ok(self.files.read().unwrap().get(&clean).cloned())
    }

    fn exists(&self, key: &str) -> bool {
        validate_storage_key(key)
            .map(|c| self.files.read().unwrap().contains_key(&c))
            .unwrap_or(false)
    }

    fn delete(&self, key: &str) -> Result<bool, String> {
        let clean = validate_storage_key(key)?;
        Ok(self.files.write().unwrap().remove(&clean).is_some())
    }

    fn list(&self, prefix: &str) -> Result<Vec<String>, String> {
        Ok(self
            .files
            .read()
            .unwrap()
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
        let expires = now_unix() + ttl_secs;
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
    pub client: OutboundClient,
}

impl S3Disk {
    pub fn new(
        endpoint: impl Into<String>,
        bucket: impl Into<String>,
        region: impl Into<String>,
        access_key: impl Into<String>,
        secret_key: impl Into<String>,
    ) -> Self {
        Self {
            endpoint: endpoint.into().trim_end_matches('/').to_string(),
            bucket: bucket.into(),
            region: region.into(),
            access_key: access_key.into(),
            secret_key: secret_key.into(),
            client: OutboundClient::new(),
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

    /// Computes AWS SigV4 Authorization & `x-amz-*` headers for a request.
    pub fn sign_headers(
        &self,
        method: &str,
        canonical_uri: &str,
        query: &str,
        payload: &[u8],
        amz_date: &str, // e.g. "20261217T120000Z"
    ) -> Vec<(String, String)> {
        let date_stamp = &amz_date[..8];
        let payload_hash = sha256_hex(payload);
        let host = self
            .endpoint
            .split("://")
            .nth(1)
            .unwrap_or(&self.endpoint)
            .split('/')
            .next()
            .unwrap_or("");

        let canonical_headers = format!(
            "host:{}\nx-amz-content-sha256:{}\nx-amz-date:{}\n",
            host, payload_hash, amz_date
        );
        let signed_headers = "host;x-amz-content-sha256;x-amz-date";
        let canonical_request = format!(
            "{}\n{}\n{}\n{}\n{}\n{}",
            method, canonical_uri, query, canonical_headers, signed_headers, payload_hash
        );
        let scope = format!("{}/{}/s3/aws4_request", date_stamp, self.region);
        let string_to_sign = format!(
            "AWS4-HMAC-SHA256\n{}\n{}\n{}",
            amz_date,
            scope,
            sha256_hex(canonical_request.as_bytes())
        );

        let k_date = hmac_sha256(format!("AWS4{}", self.secret_key).as_bytes(), date_stamp.as_bytes());
        let k_region = hmac_sha256(&k_date, self.region.as_bytes());
        let k_service = hmac_sha256(&k_region, b"s3");
        let k_signing = hmac_sha256(&k_service, b"aws4_request");
        let signature = hex_encode(&hmac_sha256(&k_signing, string_to_sign.as_bytes()));

        let auth = format!(
            "AWS4-HMAC-SHA256 Credential={}/{}, SignedHeaders={}, Signature={}",
            self.access_key, scope, signed_headers, signature
        );
        vec![
            ("x-amz-date".to_string(), amz_date.to_string()),
            ("x-amz-content-sha256".to_string(), payload_hash),
            ("Authorization".to_string(), auth),
        ]
    }

    pub fn put_object(&self, key: &str, data: &[u8], amz_date: &str) -> Result<(), String> {
        let uri = self.canonical_uri(key)?;
        let headers = self.sign_headers("PUT", &uri, "", data, amz_date);
        let mut req = OutboundRequest::new("PUT", format!("{}{}", self.endpoint, uri)).body(data.to_vec());
        for (k, v) in headers {
            req = req.header(k, v);
        }
        let res = self.client.send(&req)?;
        if res.status == 200 || res.status == 201 {
            Ok(())
        } else {
            Err(format!("S3 PUT failed with HTTP {}", res.status))
        }
    }

    pub fn get_object(&self, key: &str, amz_date: &str) -> Result<Option<Vec<u8>>, String> {
        let uri = self.canonical_uri(key)?;
        let headers = self.sign_headers("GET", &uri, "", b"", amz_date);
        let mut req = OutboundRequest::new("GET", format!("{}{}", self.endpoint, uri));
        for (k, v) in headers {
            req = req.header(k, v);
        }
        let res = self.client.send(&req)?;
        if res.status == 404 {
            return Ok(None);
        }
        if res.status == 200 {
            Ok(Some(res.body))
        } else {
            Err(format!("S3 GET failed with HTTP {}", res.status))
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::http::outbound::OutboundResponse;

    #[test]
    fn local_disk_blocks_traversal_symlinks_and_signs_urls() {
        let tmp = std::env::temp_dir().join(format!("lyn_storage_test_{}", now_unix()));
        let _ = fs::remove_dir_all(&tmp);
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
            let outside = std::env::temp_dir().join("lyn_outside_secret.txt");
            let _ = fs::write(&outside, b"secret");
            let link = tmp.join("evil_link.txt");
            let _ = std::os::unix::fs::symlink(&outside, &link);
            assert!(disk.get("evil_link.txt").is_err());
            let _ = fs::remove_file(&outside);
        }
        let _ = fs::remove_dir_all(&tmp);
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
}
