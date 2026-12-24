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
//!
//! Users and sessions are in memory (`AuthManager::new`) or in the database (`AuthManager::with_database`): see `store`.

pub mod oauth;
pub mod permissions;
pub mod store;

pub use oauth::{OAuthClient, OAuthProviderConfig, OAuthUser, OAUTH_STATE_COOKIE, OAUTH_STATE_TYPE};
pub use permissions::{check_grants, perm_matches, PermissionObject, Permissions, Role, UserGroup};
pub use store::{DatabaseSessions, DatabaseUsers, MemorySessions, MemoryUsers, SessionStore, UserStore};

use std::collections::{BTreeMap, BTreeSet};
use std::fs;
use std::path::{Path, PathBuf};
use std::sync::{Arc, RwLock};

use crate::crypto::{
    base64url_decode, base64url_encode, ct_eq, hash_password, hmac_sha256,
    password_needs_rehash, random_hex, verify_dummy_password, verify_password, DEFAULT_PBKDF2_ROUNDS,
};
use crate::db::{Connection, SqlValue};
use crate::http::middleware::{in_secs, now_unix, RateLimiter};
use crate::http::request::Request;
use crate::http::response::{CookieOptions, Response};
use crate::http::rpc::{add_cookie, RpcError};
use crate::http::security::require_secret;
use crate::json::Json;
use crate::sync::Held;

pub const AUTH_TOKEN_TYPE: &str = "lyn-auth";
pub const SESSION_COOKIE_NAME: &str = "lyn_session";
pub const DEFAULT_SESSION_TTL_SECS: u64 = 8 * 3600;

#[derive(Clone)]
pub struct AuthUser {
    pub id: String,
    pub email: String,
    pub name: String,
    pub password_hash: String,
    pub roles: Vec<String>,
}

impl std::fmt::Debug for AuthUser {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "AuthUser({}, {})", self.id, self.email)
    }
}

#[derive(Clone)]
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
    /// The size and time of the file when it was read last: other processes add to it
    seen: Arc<RwLock<Option<(u64, std::time::SystemTime)>>>,
    file_path: Option<PathBuf>,
    db: Option<Connection>,
}

impl TokenRevocations {
    pub fn memory() -> Self {
        Self::default()
    }

    /// In the table `_lyn_revoked_tokens`.
    pub fn database(db: &Connection) -> Result<Self, String> {
        db.prepare("revoked tokens", |db| db.exec("CREATE TABLE IF NOT EXISTS _lyn_revoked_tokens (id TEXT PRIMARY KEY, revoked_at INTEGER NOT NULL)"))?;
        Ok(Self { db: Some(db.clone()), ..Self::default() })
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
        let new = Self { file_path: Some(p.clone()), ..Self::default() };
        new.read_file(&p).map_err(|e| format!("{}: {}", p.display(), e))?;
        Ok(new)
    }

    /// Adds what is in the file by now. (What is known stays, also when somebody empties the file.)
    fn read_file(&self, file: &Path) -> std::io::Result<()> {
        let now = match fs::metadata(file) {
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Ok(()),
            m => m.and_then(|m| Ok((m.len(), m.modified()?)))?,
        };
        if *self.seen.read().held() == Some(now) {
            return Ok(());
        }
        let text = fs::read(file)?;
        self.revoked.write().held().extend(String::from_utf8_lossy(&text).lines().map(str::trim).filter(|s| !s.is_empty()).map(str::to_string));
        *self.seen.write().held() = Some(now);
        Ok(())
    }

    pub fn revoke(&self, jti: &str) {
        if let Some(db) = &self.db {
            if let Err(e) = db.execute("INSERT OR IGNORE INTO _lyn_revoked_tokens (id, revoked_at) VALUES (?, ?)", &[jti.into(), SqlValue::Int(now_unix() as i64)]) {
                eprintln!("[lyn] a token wasn't revoked: {}", e);
            }
        }
        self.revoked.write().held().insert(jti.to_string());
        if let Some(p) = &self.file_path {
            // (added at the end: another process may have added others)
            let mut how = fs::OpenOptions::new();
            how.create(true).append(true);
            #[cfg(unix)]
            std::os::unix::fs::OpenOptionsExt::mode(&mut how, 0o600);
            if let Err(e) = how.open(p).and_then(|mut f| std::io::Write::write_all(&mut f, format!("\n{jti}\n").as_bytes())) {
                eprintln!("[lyn] a revoked token isn't in {}: {}", p.display(), e);
            }
        }
    }

    pub fn is_revoked(&self, jti: &str) -> bool {
        if self.revoked.read().held().contains(jti) {
            return true;
        }
        if self.file_path.as_ref().is_some_and(|p| self.read_file(p).is_err()) || self.revoked.read().held().contains(jti) {
            return true;
        }
        // (a token counts as revoked when the database can't say)
        self.db.as_ref().is_some_and(|db| db.scalar_int("SELECT COUNT(*) FROM _lyn_revoked_tokens WHERE id = ?", &[jti.into()]).map_or(true, |n| n > 0))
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
    /// How far the clocks of two servers may be apart when a token's times are checked
    pub token_leeway_secs: u64,
    users: Arc<dyn UserStore>,
    sessions: Arc<dyn SessionStore>,
    attempts: RateLimiter,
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
            token_leeway_secs: 30,
            users: Arc::new(MemoryUsers::default()),
            sessions: Arc::new(MemorySessions::default()),
            attempts: RateLimiter::new(),
            gates: Arc::new(RwLock::new(BTreeMap::new())),
            revocations: TokenRevocations::memory(),
            permissions: Permissions::new(),
        })
    }

    /// Users in the table `users` (made when it isn't there), sessions and ended tokens in tables of Lyn. A restart signs
    /// nobody out, and several processes share them. In the setup file, `s.open_auth()` does this with the app's database.
    pub fn with_database(secret: &str, production: bool, db: &Connection) -> Result<Self, String> {
        let mut a = Self::new(secret, production)?.with_users(DatabaseUsers::new(db)?).with_sessions(DatabaseSessions::new(db)?);
        a.revocations = TokenRevocations::database(db)?;
        Ok(a)
    }

    pub fn with_users(mut self, users: impl UserStore + 'static) -> Self {
        self.users = Arc::new(users);
        self
    }

    pub fn with_sessions(mut self, sessions: impl SessionStore + 'static) -> Self {
        self.sessions = Arc::new(sessions);
        self
    }

    pub fn with_permissions(mut self, perms: Permissions) -> Self {
        self.permissions = perms;
        self
    }

    /// Adds a user, or changes the one with the same id.
    pub fn add_user(&self, user: AuthUser) {
        or_say(self.users.put(user));
    }

    /// A new account: checks the address and that the password has 8 characters or more, and gives the user with its id.
    /// What is wrong with them is an error for the visitor (422); what the database says is for the log.
    pub fn sign_up(&self, email: &str, name: &str, password: &str) -> Result<AuthUser, RpcError> {
        let email = email.trim();
        if !crate::validation::is_email(email) {
            return Err(RpcError::new(422, "That isn't an email address"));
        }
        check_new_password(password)?;
        let password_hash = hash_password(password, self.password_rounds).map_err(|e| RpcError::internal(e.to_string()))?;
        let user = AuthUser { id: String::new(), email: email.into(), name: name.trim().into(), password_hash, roles: Vec::new() };
        self.users.add(user).map_err(|e| {
            if e == store::TAKEN { RpcError::new(422, e) } else { RpcError::internal(format!("sign_up: {}", e)) }
        })
    }

    /// Gives a user another password, and ends all their sessions but the one of `req`.
    pub fn set_password(&self, user_id: &str, password: &str, req: Option<&Request>) -> Result<(), RpcError> {
        check_new_password(password)?;
        let hash = hash_password(password, self.password_rounds).map_err(|e| RpcError::internal(e.to_string()))?;
        self.users.set_password_hash(user_id, &hash)?;
        let keep = req.and_then(|r| self.extract_session_id(r));
        Ok(self.sessions.remove_user(user_id, keep.as_deref())?)
    }

    /// Ends all sessions of a user.
    pub fn end_sessions(&self, user_id: &str) -> Result<(), String> {
        self.sessions.remove_user(user_id, None)
    }

    /// Signs in with address and password, in a server function or an endpoint: the answer gets the cookie of a new session,
    /// and the one the browser had ends. After ten tries in a minute for one account from one address, or fifty from one
    /// address, it is an error with the status 429.
    pub fn sign_in(&self, req: &Request, email: &str, password: &str) -> Result<AuthUser, RpcError> {
        let from = crate::http::security::counted_as(req.visitor());
        let key = format!("{} {}", from, crate::crypto::sha256_hex(email.trim().to_lowercase().as_bytes()));
        for (key, max) in [(from, 50), (key, 10)] {
            let r = self.attempts.check(&key, max, 60);
            if !r.allowed {
                return Err(RpcError::new(429, format!("Too many tries. Please wait {} seconds", r.retry_after.max(1))));
            }
        }
        // (a right password isn't called wrong because the database can't say)
        let later = |e: String| {
            or_say::<()>(Err(e));
            RpcError::new(503, "Signing in doesn't work at the moment. Please try again later")
        };
        let user = self.check_password(email.trim(), password).map_err(later)?.ok_or_else(|| RpcError::unauthorized("Wrong address or password"))?;
        self.start_session(req, &user.id).map_err(later)?;
        Ok(user)
    }

    /// Signs in somebody you know from elsewhere, such as an OAuth provider, or who just signed up. As `sign_in` does, it
    /// adds the cookie to the answer.
    pub fn start_session(&self, req: &Request, user_id: &str) -> Result<SessionData, String> {
        if let Some(old) = self.extract_session_id(req) {
            self.sessions.remove(&old)?;
        }
        let session = self.new_session(user_id)?;
        add_cookie(SESSION_COOKIE_NAME, &self.sign_session_id(&session.id), self.cookie_options(req.is_https, Some(self.session_ttl_secs.min(i64::MAX as u64) as i64)));
        Ok(session)
    }

    /// Ends the session of a request, in a server function or an endpoint.
    pub fn sign_out(&self, req: &Request) {
        if let Some(sid) = self.extract_session_id(req) {
            or_say(self.sessions.remove(&sid).map(|_| ()));
        }
        add_cookie(SESSION_COOKIE_NAME, "", self.cookie_options(req.is_https, Some(0)));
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
        self.users.put(user.clone())?;
        Ok(user)
    }

    pub fn find_user(&self, id: &str) -> Option<AuthUser> {
        or_say(self.users.find(id))
    }

    pub fn list_users(&self) -> Vec<AuthUser> {
        or_say(self.users.all())
    }

    /// The same as `find_user`, and why the accounts can't be asked: for who must tell that from no account.
    pub(crate) fn look_up(&self, id: &str) -> Result<Option<AuthUser>, String> {
        self.users.find(id)
    }

    pub(crate) fn all_users(&self) -> Result<Vec<AuthUser>, String> {
        self.users.all()
    }

    pub(crate) fn with_role(&self, roles: &[&str]) -> Result<Vec<AuthUser>, String> {
        self.users.with_role(roles)
    }

    pub(crate) fn of_email(&self, email: &str) -> Result<Option<AuthUser>, String> {
        self.users.find_by_email(email)
    }

    pub fn define_gate(
        &self,
        ability: impl Into<String>,
        pred: impl Fn(&AuthUser, &str) -> bool + Send + Sync + 'static,
    ) {
        self.gates.write().held().insert(ability.into(), Arc::new(pred));
    }

    /// Authenticates by email/password with constant-time dummy hash for unknown users & automatic rehash (H-15).
    pub fn attempt(&self, email: &str, password: &str) -> Option<AuthUser> {
        or_say(self.check_password(email, password))
    }

    /// The same, and why the accounts can't be asked.
    pub(crate) fn check_password(&self, email: &str, password: &str) -> Result<Option<AuthUser>, String> {
        let Some(mut user) = self.users.find_by_email(email)? else {
            verify_dummy_password(password, self.password_rounds);
            return Ok(None);
        };
        if !verify_password(password, &user.password_hash) {
            return Ok(None);
        }
        // A new hash when this one has fewer rounds than `password_rounds` asks for (H-15)
        if password_needs_rehash(&user.password_hash, self.password_rounds) {
            if let Ok(new_hash) = hash_password(password, self.password_rounds) {
                or_say(self.users.set_password_hash(&user.id, &new_hash));
                user.password_hash = new_hash;
            }
        }
        Ok(Some(user))
    }

    fn new_session(&self, user_id: &str) -> Result<SessionData, String> {
        let sid = random_hex(32).map_err(|e| e.to_string())?;
        let csrf = random_hex(24).map_err(|e| e.to_string())?;
        let session = SessionData {
            id: sid,
            user_id: Some(user_id.to_string()),
            impersonator_id: None,
            csrf_token: csrf,
            flash: BTreeMap::new(),
            data: BTreeMap::new(),
            expires_at: in_secs(self.session_ttl_secs),
        };
        self.sessions.save(&session)?;
        Ok(session)
    }

    /// Creates a brand-new server-side session with rotated CSPRNG ID & CSRF token (H-11).
    pub fn login(&self, user_id: &str, req_is_https: bool, res: &mut Response) -> Result<SessionData, String> {
        let session = self.new_session(user_id)?;
        let signed = self.sign_session_id(&session.id);
        let opts = self.cookie_options(req_is_https, Some(self.session_ttl_secs.min(i64::MAX as u64) as i64));
        res.set_cookie(SESSION_COOKIE_NAME, &signed, &opts)?;
        Ok(session)
    }

    /// Rotates session ID & CSRF token on privilege change (H-11).
    pub fn regenerate_session(&self, old_sid: &str, req_is_https: bool, res: &mut Response) -> Result<SessionData, String> {
        let Some(mut sess) = self.sessions.remove(old_sid)? else {
            return Err("Session not found".to_string());
        };
        let new_sid = random_hex(32).map_err(|e| e.to_string())?;
        let new_csrf = random_hex(24).map_err(|e| e.to_string())?;
        sess.id = new_sid.clone();
        sess.csrf_token = new_csrf;
        sess.expires_at = in_secs(self.session_ttl_secs);
        self.sessions.save(&sess)?;
        let signed = self.sign_session_id(&new_sid);
        let opts = self.cookie_options(req_is_https, Some(self.session_ttl_secs.min(i64::MAX as u64) as i64));
        res.set_cookie(SESSION_COOKIE_NAME, &signed, &opts)?;
        Ok(sess)
    }

    /// Server-side session invalidation + cookie expiration on logout (H-11).
    pub fn logout(&self, req: &Request, res: &mut Response) {
        if let Some(sid) = self.extract_session_id(req) {
            or_say(self.sessions.remove(&sid).map(|_| ()));
        }
        let opts = self.cookie_options(req.is_https, Some(0));
        let _ = res.set_cookie(SESSION_COOKIE_NAME, "", &opts);
    }

    pub fn session(&self, req: &Request) -> Option<SessionData> {
        let sid = self.extract_session_id(req)?;
        or_say(self.sessions.load(&sid)).filter(|s| s.expires_at > now_unix())
    }

    /// Changes what is in the session of a request: `s.data.insert("cart".into(), Json::Int(3))`. False when there is none.
    pub fn change_session(&self, req: &Request, mut f: impl FnMut(&mut SessionData)) -> Result<bool, String> {
        match self.extract_session_id(req) {
            Some(sid) => self.sessions.change(&sid, &mut f),
            None => Ok(false),
        }
    }

    /// Leaves a message for the next page, which takes it with `take_flash`.
    pub fn flash(&self, req: &Request, key: &str, message: &str) -> Result<bool, String> {
        self.change_session(req, |s| drop(s.flash.insert(key.into(), message.into())))
    }

    pub fn take_flash(&self, req: &Request, key: &str) -> Option<String> {
        self.session(req)?.flash.get(key)?;
        let mut found = None;
        or_say(self.change_session(req, |s| found = s.flash.remove(key)));
        found
    }

    pub fn impersonate(&self, req: &Request, target_user_id: &str) -> Result<(), String> {
        let sid = self
            .extract_session_id(req)
            .ok_or_else(|| "No active session to impersonate in".to_string())?;
        let there = self.sessions.change(&sid, &mut |s| {
            if s.impersonator_id.is_none() {
                s.impersonator_id = s.user_id.clone();
            }
            s.user_id = Some(target_user_id.to_string());
        })?;
        if there { Ok(()) } else { Err("Session expired".to_string()) }
    }

    pub fn stop_impersonating(&self, req: &Request) -> bool {
        let Some(sid) = self.extract_session_id(req) else { return false };
        let mut back = false;
        or_say(self.sessions.change(&sid, &mut |s| {
            if let Some(orig) = s.impersonator_id.take() {
                s.user_id = Some(orig);
                back = true;
            }
        }));
        back
    }

    /// Resolves authenticated user from session cookie OR revocable Bearer token.
    pub fn user(&self, req: &Request) -> Option<AuthUser> {
        // (Studio's Account Impersonation: only in development, for a request of this computer)
        if let Some(u) = req.acting_as().and_then(|id| self.find_user(id)) {
            return Some(u);
        }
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
        claims.insert("exp", Json::Int(now.saturating_add(ttl_secs).min(i64::MAX as u64) as i64));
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
        let (now, leeway) = (now_unix() as i64, self.token_leeway_secs.min(i64::MAX as u64) as i64);
        let time = |k: &str| claims.get(k).and_then(Json::as_i64);
        if now.saturating_sub(leeway) > time("exp").unwrap_or(0) {
            return Err("Token expired".to_string());
        }
        if ["iat", "nbf"].iter().any(|k| time(k).is_some_and(|t| t > now.saturating_add(leeway))) {
            return Err("Token isn't valid yet".to_string());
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
        // (a gate may ask the database: the lock isn't held meanwhile)
        let gate = self.gates.read().held().get(ability).cloned();
        if let Some(gate) = gate {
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

fn check_new_password(password: &str) -> Result<(), RpcError> {
    if password.chars().count() < 8 {
        return Err(RpcError::new(422, "A password needs at least 8 characters"));
    }
    // (hashing takes longer the longer it is)
    if password.len() > 1024 { Err(RpcError::new(422, "That password is too long")) } else { Ok(()) }
}

/// What a store said no to. Nobody is signed in by an error.
fn or_say<T: Default>(r: Result<T, String>) -> T {
    r.unwrap_or_else(|e| {
        crate::sync::say_now_and_then(&format!("sign-in: {}", crate::dev::mask::message(&e)));
        T::default()
    })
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

    const SECRET: &str = "0123456789abcdef0123456789abcdef";

    /// The account that the developer chose in Studio comes before who is signed in, for as long as there is one.
    #[test]
    fn acts_as_another_account() {
        let mut a = AuthManager::new(SECRET, false).unwrap();
        a.password_rounds = 1000;
        for (id, email) in [("7", "ann@lyn.test"), ("8", "bob@lyn.test")] {
            a.create_user_with_password(id, email, "", "correct horse", vec![]).unwrap();
        }
        let mut res = Response::text(200, "");
        a.login("7", false, &mut res).unwrap();
        let mut req = Request::new("GET", "/");
        req.set_header("Cookie", res.header("Set-Cookie").unwrap().split(';').next().unwrap());
        let who = |id: Option<&str>| {
            let mut r = req.clone();
            r.acting_as = id.map(str::to_string);
            a.user(&r).map(|u| u.id)
        };
        assert_eq!((who(None).as_deref(), who(Some("8")).as_deref(), who(Some("99")).as_deref()), (Some("7"), Some("8"), Some("7")), "nobody becomes an account that is gone");
        assert!(a.user(&Request::new("GET", "/")).is_none());
    }

    /// A store of the app's own that says nothing about roles is asked for its first thousand users.
    #[test]
    fn a_store_without_a_search_for_roles() {
        struct Own(MemoryUsers);
        impl UserStore for Own {
            fn find(&self, id: &str) -> Result<Option<AuthUser>, String> { self.0.find(id) }
            fn find_by_email(&self, email: &str) -> Result<Option<AuthUser>, String> { self.0.find_by_email(email) }
            fn all(&self) -> Result<Vec<AuthUser>, String> { self.0.all() }
            fn add(&self, user: AuthUser) -> Result<AuthUser, String> { self.0.add(user) }
            fn put(&self, user: AuthUser) -> Result<(), String> { self.0.put(user) }
            fn set_password_hash(&self, id: &str, hash: &str) -> Result<(), String> { self.0.set_password_hash(id, hash) }
        }
        let mut a = AuthManager::new(SECRET, false).unwrap().with_users(Own(MemoryUsers::default()));
        a.password_rounds = 1000;
        for (id, role) in [("1", "Admin "), ("2", "member"), ("3", "administrator")] {
            a.create_user_with_password(id, &format!("{id}@lyn.test"), "", "correct horse", vec![role.into()]).unwrap();
        }
        assert_eq!(a.with_role(&["owner", "admin"]).unwrap().into_iter().map(|u| u.id).collect::<Vec<_>>(), ["1"]);
        assert_eq!(a.of_email("2@LYN.test").unwrap().map(|u| u.id).as_deref(), Some("2"));
    }

    /// A right password isn't called wrong because the database can't say, and nobody is half signed in.
    #[cfg(feature = "sqlite")]
    #[test]
    fn signing_in_without_the_database() {
        let db = crate::db::Connection::open_memory().unwrap();
        let mut a = AuthManager::with_database(SECRET, false, &db).unwrap();
        a.password_rounds = 1000;
        a.create_user_with_password("1", "ann@lyn.test", "", "correct horse", vec![]).unwrap();
        let sign_in = |password: &str| a.sign_in(&Request::new("POST", "/"), "ann@lyn.test", password).map(|u| u.id).map_err(|e| (e.status, e.message));
        let away = Err((503, "Signing in doesn't work at the moment. Please try again later".to_string()));
        assert_eq!((sign_in("correct horse"), sign_in("wrong").map_err(|e| e.0)), (Ok("1".into()), Err(401)));
        for (breaks, mends) in [
            ("ALTER TABLE users RENAME COLUMN password_hash TO away", "ALTER TABLE users RENAME COLUMN away TO password_hash"),
            ("ALTER TABLE _lyn_sessions RENAME TO away", "ALTER TABLE away RENAME TO _lyn_sessions"),
        ] {
            db.exec(breaks).unwrap();
            assert_eq!(sign_in("correct horse"), away, "{breaks}");
            db.exec(mends).unwrap();
        }
        assert_eq!(sign_in("correct horse"), Ok("1".into()));
    }

    /// A request with the cookies that the answer to the last one set.
    fn next(req: &mut Request) -> Request {
        let mut res = Response::text(200, "");
        crate::http::rpc::attach_pending_cookies(&mut res, false);
        let mut r = Request::new("GET", "/");
        r.remote_addr = req.remote_addr.clone();
        match res.header("Set-Cookie") {
            Some(c) => r.set_header("Cookie", c.split(';').next().unwrap()),
            None => r.set_header("Cookie", req.header("cookie").unwrap_or("")),
        }
        r
    }

    fn signs_in(make: &dyn Fn() -> AuthManager) {
        let mut a = make();
        a.password_rounds = 1000;
        let ann = a.sign_up(" Ann@lyn.test ", "Ann", "correct horse").unwrap();
        assert_eq!(a.sign_up("ann@LYN.test", "", "battery staple").unwrap_err().message, store::TAKEN);
        for (email, password) in [("ann", "correct horse"), ("a b@lyn.test", "correct horse"), ("x@lyn.test", "short")] {
            assert!(a.sign_up(email, "", password).is_err());
        }
        let mut req = Request::new("POST", "/");
        req.remote_addr = "203.0.113.5".into();
        assert_eq!(a.sign_in(&req, "ann@lyn.test", "wrong").unwrap_err().status, 401);
        assert!(a.user(&next(&mut req)).is_none());
        a.sign_in(&req, "ANN@lyn.test", "correct horse").unwrap();
        let mut one = next(&mut req);
        assert_eq!(a.user(&one).unwrap().id, ann.id);
        assert!(a.flash(&one, "saved", "Done").unwrap());
        a.change_session(&one, |s| drop(s.data.insert("cart".into(), Json::Int(3)))).unwrap();

        // A process of its own, or one after a restart
        let b = make();
        assert_eq!(b.user(&one).is_some(), b.list_users().len() == 1);

        assert_eq!(a.session(&one).unwrap().data["cart"], Json::Int(3));
        assert_eq!((a.take_flash(&one, "saved").as_deref(), a.take_flash(&one, "saved")), (Some("Done"), None));
        // Signing in again ends the session that was there, so nobody can prepare one for somebody else
        a.sign_in(&one, "ann@lyn.test", "correct horse").unwrap();
        let two = next(&mut one);
        assert!(a.user(&one).is_none() && a.user(&two).is_some());
        // Another password ends the other sessions
        a.start_session(&Request::new("GET", "/"), &ann.id).unwrap();
        let elsewhere = next(&mut Request::new("GET", "/"));
        assert!(a.user(&elsewhere).is_some());
        a.set_password(&ann.id, "battery staple", Some(&two)).unwrap();
        assert!(a.user(&elsewhere).is_none() && a.user(&two).is_some());
        assert!(a.attempt("ann@lyn.test", "correct horse").is_none() && a.attempt("ann@lyn.test", "battery staple").is_some());
        a.add_user(AuthUser { id: "77".into(), email: "bob@lyn.test".into(), name: "Bob".into(), password_hash: "x".into(), roles: vec!["cook".into()] });
        assert_eq!(a.find_user("77").unwrap().roles, ["cook"]);
        a.impersonate(&two, "77").unwrap();
        assert_eq!(a.user(&two).unwrap().name, "Bob");
        assert!(a.stop_impersonating(&two) && a.user(&two).unwrap().id == ann.id);
        a.sign_out(&two);
        assert!(a.user(&two).is_none());
        let _ = next(&mut Request::new("GET", "/"));

        for n in 0..12 {
            let e = a.sign_in(&req, "bob@lyn.test", "guess").unwrap_err();
            assert_eq!(e.status, if n < 10 { 401 } else { 429 });
        }
        // Whoever has one IPv6 address has all of its network
        for n in 0..52 {
            req.remote_addr = format!("2001:db8:1:{}::{n:x}", n / 51);
            let (who, limit) = if n < 11 { ("bob@lyn.test".to_string(), 10) } else { (format!("{n}@lyn.test"), 50) };
            let e = a.sign_in(&req, &who, "guess").unwrap_err();
            assert_eq!(e.status, if n < limit || n == 51 { 401 } else { 429 }, "{n}");
        }
    }

    #[test]
    fn sign_in_in_memory() {
        signs_in(&|| AuthManager::new(SECRET, true).unwrap());
    }

    #[test]
    #[cfg(feature = "sqlite")]
    fn sign_in_with_the_database() {
        let db = Connection::open_memory().unwrap();
        signs_in(&|| AuthManager::with_database(SECRET, true, &db).unwrap());
        let a = AuthManager::with_database(SECRET, true, &db).unwrap();
        let s = a.start_session(&Request::new("GET", "/"), "1").unwrap();
        let kept = db.scalar_string("SELECT group_concat(id || data) FROM _lyn_sessions", &[]).unwrap().unwrap();
        assert!(!kept.contains(&s.id), "the table has no id that works");
        let req = next(&mut Request::new("GET", "/"));
        assert!(a.user(&req).is_some());
        db.exec("UPDATE _lyn_sessions SET expires_at = 1").unwrap();
        assert!(a.user(&req).is_none() && !a.flash(&req, "a", "b").unwrap());
        // Ended tokens stay so for everybody
        let (token, id) = a.issue_token("1", 60).unwrap();
        a.revocations.revoke(&id);
        assert!(AuthManager::with_database(SECRET, true, &db).unwrap().verify_token(&token).unwrap_err().contains("revoked"));
        // A table of the app's own, whose ids are texts
        db.exec("CREATE TABLE people (id TEXT PRIMARY KEY, email TEXT, password_hash TEXT); CREATE TABLE things (id INTEGER)").unwrap();
        assert!(DatabaseUsers::table(&db, "things").err().unwrap().contains("no column email"));
        assert!(DatabaseUsers::table(&db, "x\"; DROP TABLE users; --").is_err());
        let mut p = AuthManager::new(SECRET, true).unwrap().with_users(DatabaseUsers::table(&db, "people").unwrap());
        p.password_rounds = 1000;
        let u = p.sign_up("cy@lyn.test", "Cy", "correct horse").unwrap();
        assert!(u.id.len() == 32 && p.find_user(&u.id).is_some());
    }

    #[test]
    fn clocks_may_differ_a_little() {
        let mut a = AuthManager::new(SECRET, true).unwrap();
        let token = |iat: i64, exp: i64| {
            let claims = Json::from_pairs([("typ", Json::from(AUTH_TOKEN_TYPE)), ("aud", Json::from("lyn-app")), ("sub", Json::from("1")), ("iat", Json::Int(iat)), ("exp", Json::Int(exp))]);
            let p = base64url_encode(claims.to_json_string().as_bytes());
            format!("{}.{}", p, base64url_encode(&hmac_sha256(SECRET.as_bytes(), p.as_bytes())))
        };
        let now = now_unix() as i64;
        assert!(a.verify_token(&token(now - 90, now - 10)).is_ok() && a.verify_token(&token(now + 10, now + 90)).is_ok());
        assert!(a.verify_token(&token(now - 90, now - 40)).is_err() && a.verify_token(&token(now + 50, now + 90)).is_err());
        assert!(a.verify_token(&token(now - 90, -5)).is_err());
        a.token_leeway_secs = 0;
        assert!(a.verify_token(&token(now - 90, now - 10)).is_err());
    }

    /// A token that was ended stays so for a process that starts later, and one for something else is none.
    #[test]
    fn tokens_of_another_process_and_purpose() {
        let temp = crate::temp::Temp::new("lyn_tokens");
        let file = temp.join("tokens/ended.txt");
        let make = || {
            let mut a = AuthManager::new(SECRET, false).unwrap();
            (a.password_rounds, a.revocations) = (1000, TokenRevocations::file(&file).unwrap());
            a.create_user_with_password("1", "ann@lyn.test", "Ann", "correct horse", vec![]).unwrap();
            a
        };
        let a = make();
        let (token, jti) = a.issue_token("1", u64::MAX).unwrap();
        let mut req = Request::new("GET", "/");
        req.set_header("Authorization", format!("Bearer {token}"));
        assert_eq!(format!("{:?}", a.user(&req).unwrap()), "AuthUser(1, ann@lyn.test)");
        let b = make();
        assert!(b.user(&req).is_some());
        a.revocations.revoke(&jti);
        b.revocations.revoke("another");
        assert!(a.user(&req).is_none() && b.user(&req).is_none(), "also in one that started before");
        assert!(a.revocations.is_revoked("another"));
        fs::write(&file, "").unwrap();
        assert!(a.revocations.is_revoked(&jti));
        a.revocations.revoke(&jti);
        assert_eq!(make().verify_token(&token).unwrap_err(), "Token has been revoked");
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            assert_eq!(fs::metadata(&file).unwrap().permissions().mode() & 0o777, 0o600);
        }
        for (typ, aud, says) in [("lyn-storage-url", "lyn-app", "Invalid token purpose"), (AUTH_TOKEN_TYPE, "another-app", "Invalid token audience")] {
            let claims = Json::from_pairs([("typ", Json::from(typ)), ("aud", Json::from(aud)), ("sub", Json::from("1")), ("exp", Json::Int(i64::MAX))]);
            let text = base64url_encode(claims.to_json_string().as_bytes());
            let signed = format!("{text}.{}", base64url_encode(&hmac_sha256(SECRET.as_bytes(), text.as_bytes())));
            assert_eq!(a.verify_token(&signed).unwrap_err(), says);
        }
        assert_eq!(a.verify_token("nothing").unwrap_err(), "Malformed token");
    }

    fn sessions_change(mut a: AuthManager) {
        a.password_rounds = 1000;
        for (id, name) in [("1", "ann"), ("2", "bob")] {
            a.create_user_with_password(id, &format!("{name}@lyn.test"), name, "correct horse", vec![]).unwrap();
        }
        let with = |res: &Response| {
            let mut r = Request::new("GET", "/");
            r.set_header("Cookie", res.header("Set-Cookie").unwrap().split(';').next().unwrap());
            r
        };
        let mut res = Response::text(200, "");
        let old = a.login("1", false, &mut res).unwrap();
        let before = with(&res);
        assert!(a.verify_csrf(&before, &old.csrf_token) && !a.verify_csrf(&before, "") && !a.verify_csrf(&Request::new("GET", "/"), &old.csrf_token));
        // More rights, another id: who knew the old one has nothing
        let mut res = Response::text(200, "");
        let new = a.regenerate_session(&old.id, false, &mut res).unwrap();
        let after = with(&res);
        assert!(a.user(&before).is_none() && a.user(&after).is_some_and(|u| u.id == "1") && new.csrf_token != old.csrf_token);
        assert_eq!(a.regenerate_session(&old.id, false, &mut res).err().as_deref(), Some("Session not found"));
        a.end_sessions("1").unwrap();
        assert!(a.user(&after).is_none());
        // One without an end isn't over at once
        a.session_ttl_secs = u64::MAX;
        let mut res = Response::text(200, "");
        a.login("2", false, &mut res).unwrap();
        assert!(res.header("Set-Cookie").unwrap().contains("; Max-Age=9223372036854775807;") && a.user(&with(&res)).is_some_and(|u| u.id == "2"));
        // A gate decides alone
        a.define_gate("orders.own", |u, ability| u.id == "1" && ability == "orders.own");
        let may = |id: &str| a.can(a.find_user(id).as_ref(), "orders.own");
        assert_eq!((may("1"), may("2"), may("3")), (true, false, false));
    }

    #[test]
    fn sessions_with_another_id_and_without_an_end() {
        sessions_change(AuthManager::new(SECRET, false).unwrap());
        #[cfg(feature = "sqlite")]
        sessions_change(AuthManager::with_database(SECRET, false, &Connection::open_memory().unwrap()).unwrap());
    }

    /// A gate of the app's own decides before the roles do, and for nobody who isn't signed in.
    #[test]
    fn a_gate_decides_before_the_roles() {
        let auth = AuthManager::new("0123456789abcdef0123456789abcdef", false).unwrap();
        let role = auth.permissions.create_role("Desk", "", "").unwrap();
        auth.permissions.set_role_permissions(role.id, vec!["desk.*".into()]).unwrap();
        auth.permissions.assign_role_to_user("ann", role.id).unwrap();
        let user = |id: &str| AuthUser { id: id.into(), email: format!("{id}@example.com"), name: id.into(), roles: Vec::new(), password_hash: String::new() };
        let (ann, bo) = (user("ann"), user("bo"));
        assert!(auth.can(Some(&ann), "desk.open") && !auth.can(Some(&bo), "desk.open") && !auth.can(None, "desk.open"));
        let again = auth.clone();
        auth.define_gate("desk.open", move |u, ability| {
            // No lock is held while it runs: it may take long, or define another
            assert!(again.gates.try_write().is_ok());
            again.define_gate("later", |_, _| true);
            ability == "desk.open" && u.id == "bo"
        });
        assert!(!auth.can(Some(&ann), "desk.open") && auth.can(Some(&bo), "desk.open") && !auth.can(None, "desk.open"));
        assert!(auth.can(Some(&ann), "desk.close") && !auth.can(Some(&bo), "desk.close"), "the others are the roles' still");
        assert!(auth.can(Some(&bo), "later"));
    }
}
