//! Authentication, Sessions, CSRF, Revocable Bearer Tokens, Gates, and Impersonation.
//!
//! Security hardening:
//! - H-03: Requires >= 32 byte secret (`AuthManager::new`).
//! - H-11: `HttpOnly`, `SameSite=Lax`, `Secure` in production/HTTPS (`SESSION_SECURE_COOKIE=false` override),
//!   bounded session TTL, session ID + CSRF rotation on login/privilege change, server-side logout invalidation.
//! - H-13: Fail-closed `can()` denying guests & unknown abilities, delegating to gates & `Permissions`.
//! - H-15: PBKDF2-HMAC-SHA256 (600,000 default rounds), dummy-hash timing equalization on unknown user, rehash on login.
//! - H-16: Constant-time compares & OS CSPRNG.
//! - H-17: Signed Bearer tokens carry `typ: "lyn-auth"`, `aud`, `exp`, `jti`; revoked tokens rejected.
//! - H-30: `FileTokenRevocations` persists in `0700` dir / `0600` file.

pub mod oauth;
pub mod permissions;

pub use oauth::{OAuthClient, OAuthProviderConfig, OAuthUser, OAUTH_STATE_COOKIE, OAUTH_STATE_TYPE};
pub use permissions::{check_grants, perm_matches, PermissionObject, Permissions, Role, UserGroup};

use std::collections::{BTreeMap, BTreeSet};
use std::fs;
use std::path::PathBuf;
use std::sync::{Arc, RwLock};

use crate::crypto::{
    base64url_decode, base64url_encode, ct_eq, hash_password, hmac_sha256,
    password_needs_rehash, random_hex, verify_dummy_password, verify_password, DEFAULT_PBKDF2_ROUNDS,
};
use crate::http::middleware::now_unix;
use crate::http::request::Request;
use crate::http::response::{CookieOptions, Response};
use crate::http::security::require_secret;
use crate::json::Json;

pub const AUTH_TOKEN_TYPE: &str = "lyn-auth";
pub const SESSION_COOKIE_NAME: &str = "lyn_session";
pub const DEFAULT_SESSION_TTL_SECS: u64 = 8 * 3600;

#[derive(Debug, Clone)]
pub struct AuthUser {
    pub id: String,
    pub email: String,
    pub name: String,
    pub password_hash: String,
    pub roles: Vec<String>,
}

#[derive(Debug, Clone)]
pub struct SessionData {
    pub id: String,
    pub user_id: Option<String>,
    pub impersonator_id: Option<String>,
    pub csrf_token: String,
    pub flash: BTreeMap<String, String>,
    pub data: BTreeMap<String, Json>,
    pub expires_at: u64,
}

pub type GateFn = Arc<dyn Fn(&AuthUser, &str) -> bool + Send + Sync>;

#[derive(Clone, Default)]
pub struct TokenRevocations {
    revoked: Arc<RwLock<BTreeSet<String>>>,
    file_path: Option<PathBuf>,
}

impl TokenRevocations {
    pub fn memory() -> Self {
        Self::default()
    }

    /// File-backed token revocation store (`0700` dir / `0600` file — H-30).
    pub fn file(path: impl Into<PathBuf>) -> Result<Self, String> {
        let p = path.into();
        if let Some(parent) = p.parent() {
            fs::create_dir_all(parent).map_err(|e| e.to_string())?;
            #[cfg(unix)]
            {
                use std::os::unix::fs::PermissionsExt;
                let _ = fs::set_permissions(parent, fs::Permissions::from_mode(0o700));
            }
        }
        let mut set = BTreeSet::new();
        if let Ok(raw) = fs::read_to_string(&p) {
            for line in raw.lines().map(str::trim).filter(|s| !s.is_empty()) {
                set.insert(line.to_string());
            }
        }
        Ok(Self {
            revoked: Arc::new(RwLock::new(set)),
            file_path: Some(p),
        })
    }

    pub fn revoke(&self, jti: &str) {
        let mut set = self.revoked.write().unwrap();
        set.insert(jti.to_string());
        if let Some(p) = &self.file_path {
            let content = set.iter().cloned().collect::<Vec<_>>().join("\n");
            let _ = fs::write(p, content);
            #[cfg(unix)]
            {
                use std::os::unix::fs::PermissionsExt;
                let _ = fs::set_permissions(p, fs::Permissions::from_mode(0o600));
            }
        }
    }

    pub fn is_revoked(&self, jti: &str) -> bool {
        self.revoked.read().unwrap().contains(jti)
    }
}

#[derive(Clone)]
pub struct AuthManager {
    secret: Vec<u8>,
    pub audience: String,
    pub production: bool,
    pub secure_cookie_override: Option<bool>,
    pub session_ttl_secs: u64,
    pub password_rounds: u32,
    users: Arc<RwLock<BTreeMap<String, AuthUser>>>, // keyed by user_id
    sessions: Arc<RwLock<BTreeMap<String, SessionData>>>,
    gates: Arc<RwLock<BTreeMap<String, GateFn>>>,
    pub revocations: TokenRevocations,
    pub permissions: Permissions,
}

impl AuthManager {
    pub fn new(secret: &str, production: bool) -> Result<Self, String> {
        require_secret(secret)?;
        Ok(Self {
            secret: secret.as_bytes().to_vec(),
            audience: "lyn-app".to_string(),
            production,
            secure_cookie_override: None,
            session_ttl_secs: DEFAULT_SESSION_TTL_SECS,
            password_rounds: DEFAULT_PBKDF2_ROUNDS,
            users: Arc::new(RwLock::new(BTreeMap::new())),
            sessions: Arc::new(RwLock::new(BTreeMap::new())),
            gates: Arc::new(RwLock::new(BTreeMap::new())),
            revocations: TokenRevocations::memory(),
            permissions: Permissions::new(),
        })
    }

    pub fn with_permissions(mut self, perms: Permissions) -> Self {
        self.permissions = perms;
        self
    }

    pub fn add_user(&self, user: AuthUser) {
        self.users.write().unwrap().insert(user.id.clone(), user);
    }

    pub fn create_user_with_password(
        &self,
        id: &str,
        email: &str,
        name: &str,
        password: &str,
        roles: Vec<String>,
    ) -> Result<AuthUser, String> {
        let hash = hash_password(password, self.password_rounds).map_err(|e| e.to_string())?;
        let user = AuthUser {
            id: id.to_string(),
            email: email.to_string(),
            name: name.to_string(),
            password_hash: hash,
            roles,
        };
        self.add_user(user.clone());
        Ok(user)
    }

    pub fn find_user(&self, id: &str) -> Option<AuthUser> {
        self.users.read().unwrap().get(id).cloned()
    }

    pub fn list_users(&self) -> Vec<AuthUser> {
        self.users.read().unwrap().values().cloned().collect()
    }

    pub fn define_gate(
        &self,
        ability: impl Into<String>,
        pred: impl Fn(&AuthUser, &str) -> bool + Send + Sync + 'static,
    ) {
        self.gates.write().unwrap().insert(ability.into(), Arc::new(pred));
    }

    /// Authenticates by email/password with constant-time dummy hash for unknown users & automatic rehash (H-15).
    pub fn attempt(&self, email: &str, password: &str) -> Option<AuthUser> {
        let candidate = {
            let users = self.users.read().unwrap();
            users
                .values()
                .find(|u| u.email.eq_ignore_ascii_case(email))
                .cloned()
        };
        let Some(mut user) = candidate else {
            verify_dummy_password(password, self.password_rounds);
            return None;
        };
        if !verify_password(password, &user.password_hash) {
            return None;
        }
        // A new hash when this one has fewer rounds than `password_rounds` asks for (H-15)
        if password_needs_rehash(&user.password_hash, self.password_rounds) {
            if let Ok(new_hash) = hash_password(password, self.password_rounds) {
                user.password_hash = new_hash.clone();
                if let Some(stored) = self.users.write().unwrap().get_mut(&user.id) {
                    stored.password_hash = new_hash;
                }
            }
        }
        Some(user)
    }

    /// Creates a brand-new server-side session with rotated CSPRNG ID & CSRF token (H-11).
    pub fn login(&self, user_id: &str, req_is_https: bool, res: &mut Response) -> Result<SessionData, String> {
        let sid = random_hex(32).map_err(|e| e.to_string())?;
        let csrf = random_hex(24).map_err(|e| e.to_string())?;
        let session = SessionData {
            id: sid.clone(),
            user_id: Some(user_id.to_string()),
            impersonator_id: None,
            csrf_token: csrf,
            flash: BTreeMap::new(),
            data: BTreeMap::new(),
            expires_at: now_unix() + self.session_ttl_secs,
        };
        self.sessions.write().unwrap().insert(sid.clone(), session.clone());
        let signed = self.sign_session_id(&sid);
        let opts = self.cookie_options(req_is_https, Some(self.session_ttl_secs as i64));
        res.set_cookie(SESSION_COOKIE_NAME, &signed, &opts)?;
        Ok(session)
    }

    /// Rotates session ID & CSRF token on privilege change (H-11).
    pub fn regenerate_session(&self, old_sid: &str, req_is_https: bool, res: &mut Response) -> Result<SessionData, String> {
        let prev = self.sessions.write().unwrap().remove(old_sid);
        let Some(mut sess) = prev else {
            return Err("Session not found".to_string());
        };
        let new_sid = random_hex(32).map_err(|e| e.to_string())?;
        let new_csrf = random_hex(24).map_err(|e| e.to_string())?;
        sess.id = new_sid.clone();
        sess.csrf_token = new_csrf;
        sess.expires_at = now_unix() + self.session_ttl_secs;
        self.sessions.write().unwrap().insert(new_sid.clone(), sess.clone());
        let signed = self.sign_session_id(&new_sid);
        let opts = self.cookie_options(req_is_https, Some(self.session_ttl_secs as i64));
        res.set_cookie(SESSION_COOKIE_NAME, &signed, &opts)?;
        Ok(sess)
    }

    /// Server-side session invalidation + cookie expiration on logout (H-11).
    pub fn logout(&self, req: &Request, res: &mut Response) {
        if let Some(sid) = self.extract_session_id(req) {
            self.sessions.write().unwrap().remove(&sid);
        }
        let opts = self.cookie_options(req.is_https, Some(0));
        let _ = res.set_cookie(SESSION_COOKIE_NAME, "", &opts);
    }

    pub fn session(&self, req: &Request) -> Option<SessionData> {
        let sid = self.extract_session_id(req)?;
        let now = now_unix();
        let mut sessions = self.sessions.write().unwrap();
        if let Some(s) = sessions.get(&sid) {
            if now >= s.expires_at {
                sessions.remove(&sid);
                return None;
            }
            return Some(s.clone());
        }
        None
    }

    pub fn impersonate(&self, req: &Request, target_user_id: &str) -> Result<(), String> {
        let sid = self
            .extract_session_id(req)
            .ok_or_else(|| "No active session to impersonate in".to_string())?;
        let mut sessions = self.sessions.write().unwrap();
        let sess = sessions
            .get_mut(&sid)
            .ok_or_else(|| "Session expired".to_string())?;
        if sess.impersonator_id.is_none() {
            sess.impersonator_id = sess.user_id.clone();
        }
        sess.user_id = Some(target_user_id.to_string());
        Ok(())
    }

    pub fn stop_impersonating(&self, req: &Request) -> bool {
        let Some(sid) = self.extract_session_id(req) else { return false };
        let mut sessions = self.sessions.write().unwrap();
        if let Some(sess) = sessions.get_mut(&sid) {
            if let Some(orig) = sess.impersonator_id.take() {
                sess.user_id = Some(orig);
                return true;
            }
        }
        false
    }

    /// Resolves authenticated user from session cookie OR revocable Bearer token.
    pub fn user(&self, req: &Request) -> Option<AuthUser> {
        if let Some(sess) = self.session(req) {
            if let Some(uid) = sess.user_id {
                return self.find_user(&uid);
            }
        }
        if let Some(bearer) = req.header("authorization").and_then(|v| v.strip_prefix("Bearer ")) {
            if let Ok(claims) = self.verify_token(bearer.trim()) {
                if let Some(sub) = claims.get("sub").and_then(Json::as_str) {
                    return self.find_user(sub);
                }
            }
        }
        None
    }

    /// Issues a signed revocable Bearer token carrying `typ: "lyn-auth"`, `aud`, `sub`, `exp`, `jti` (H-17).
    pub fn issue_token(&self, user_id: &str, ttl_secs: u64) -> Result<(String, String), String> {
        let jti = random_hex(16).map_err(|e| e.to_string())?;
        let now = now_unix();
        let mut claims = Json::object();
        claims.insert("typ", Json::from(AUTH_TOKEN_TYPE));
        claims.insert("aud", Json::from(self.audience.as_str()));
        claims.insert("sub", Json::from(user_id));
        claims.insert("iat", Json::Int(now as i64));
        claims.insert("exp", Json::Int((now + ttl_secs) as i64));
        claims.insert("jti", Json::from(jti.as_str()));

        let payload_b64 = base64url_encode(claims.to_json_string().as_bytes());
        let sig_b64 = base64url_encode(&hmac_sha256(&self.secret, payload_b64.as_bytes()));
        Ok((format!("{}.{}", payload_b64, sig_b64), jti))
    }

    pub fn verify_token(&self, token: &str) -> Result<Json, String> {
        let Some((payload_b64, sig_b64)) = token.split_once('.') else {
            return Err("Malformed token".to_string());
        };
        let expected = base64url_encode(&hmac_sha256(&self.secret, payload_b64.as_bytes()));
        if !ct_eq(sig_b64.as_bytes(), expected.as_bytes()) {
            return Err("Invalid token signature".to_string());
        }
        let raw = base64url_decode(payload_b64).map_err(|_| "Invalid token base64")?;
        let claims = Json::parse(&String::from_utf8_lossy(&raw)).map_err(|_| "Invalid token JSON")?;
        if claims.get("typ").and_then(Json::as_str) != Some(AUTH_TOKEN_TYPE) {
            return Err("Invalid token purpose".to_string());
        }
        if claims.get("aud").and_then(Json::as_str) != Some(self.audience.as_str()) {
            return Err("Invalid token audience".to_string());
        }
        let exp = claims.get("exp").and_then(Json::as_i64).unwrap_or(0) as u64;
        if now_unix() > exp {
            return Err("Token expired".to_string());
        }
        if let Some(jti) = claims.get("jti").and_then(Json::as_str) {
            if self.revocations.is_revoked(jti) {
                return Err("Token has been revoked".to_string());
            }
        }
        Ok(claims)
    }

    /// Fail-closed authorization check (H-13): denies guests, checks explicit gates, then Granular RBAC `Permissions`.
    pub fn can(&self, user: Option<&AuthUser>, ability: &str) -> bool {
        let Some(u) = user else { return false };
        if let Some(gate) = self.gates.read().unwrap().get(ability).cloned() {
            return gate(u, ability);
        }
        self.permissions.check(Some(&u.id), ability)
    }

    pub fn verify_csrf(&self, req: &Request, submitted: &str) -> bool {
        let Some(sess) = self.session(req) else { return false };
        ct_eq(sess.csrf_token.as_bytes(), submitted.as_bytes())
    }

    fn cookie_options(&self, req_is_https: bool, max_age: Option<i64>) -> CookieOptions {
        // H-11: Secure is always ON in production (unless explicitly overridden with SESSION_SECURE_COOKIE=false)
        let secure = match self.secure_cookie_override {
            Some(v) => v,
            None => self.production || req_is_https,
        };
        CookieOptions {
            path: "/".to_string(),
            max_age,
            http_only: true,
            secure,
            same_site: "Lax".to_string(),
        }
    }

    fn sign_session_id(&self, sid: &str) -> String {
        let msg = format!("lyn-session:{}", sid);
        let sig = base64url_encode(&hmac_sha256(&self.secret, msg.as_bytes()));
        format!("{}.{}", sid, sig)
    }

    fn extract_session_id(&self, req: &Request) -> Option<String> {
        let raw = req.cookie(SESSION_COOKIE_NAME)?;
        let (sid, sig) = raw.split_once('.')?;
        let expected = base64url_encode(&hmac_sha256(&self.secret, format!("lyn-session:{}", sid).as_bytes()));
        if ct_eq(sig.as_bytes(), expected.as_bytes()) {
            Some(sid.to_string())
        } else {
            None
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn auth_sessions_tokens_revocation_and_fail_closed_can() {
        assert!(AuthManager::new("too-short", true).is_err());
        let mut mgr = AuthManager::new("0123456789abcdef0123456789abcdef", true).unwrap();
        mgr.password_rounds = 10_000;
        let user = mgr
            .create_user_with_password("u1", "ada@lyn.test", "Ada", "correct-horse", vec!["admin".into()])
            .unwrap();

        assert!(mgr.attempt("ada@lyn.test", "correct-horse").is_some());
        assert!(mgr.attempt("ada@lyn.test", "wrong").is_none());
        assert!(mgr.attempt("ghost@lyn.test", "wrong").is_none());

        // Production cookie is Secure even over plain HTTP (H-11)
        let mut res = Response::text(200, "ok");
        let sess = mgr.login(&user.id, false, &mut res).unwrap();
        let sc = res.header("Set-Cookie").unwrap();
        assert!(sc.contains("HttpOnly"));
        assert!(sc.contains("Secure"));
        assert!(sc.contains("SameSite=Lax"));

        // Revocable bearer token (H-17)
        let (tok, jti) = mgr.issue_token(&user.id, 300).unwrap();
        assert!(mgr.verify_token(&tok).is_ok());
        mgr.revocations.revoke(&jti);
        assert!(mgr.verify_token(&tok).is_err());

        // Fail-closed `can()` (H-13)
        assert!(!mgr.can(None, "tasks.delete"));
        assert!(!mgr.can(Some(&user), "unknown.ability"));
        let _ = sess;
    }
}
