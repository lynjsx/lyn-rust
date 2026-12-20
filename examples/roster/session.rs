//! Who is signed in: a cookie with the user's id, signed with APP_SECRET.

use lyn::Request;
use lyn::auth::AuthManager;
use lyn::config::Env;
use lyn::http::set_rpc_cookie;

const DAYS: u64 = 7;

#[derive(Clone)]
pub struct Session {
    cookie: &'static str,
    tokens: AuthManager,
    /// On a developer's computer a visitor starts as the first user, and may become any other: it is a demo.
    pub demo: bool,
}

impl Session {
    pub fn new(cookie: &'static str, env: &Env, production: bool) -> Result<Self, String> {
        let secret = match env.get("APP_SECRET").filter(|s| !s.is_empty()) {
            Some(s) => s,
            None if production => return Err("APP_SECRET is missing: `lynrs service:keygen` makes one".into()),
            None => "only for development, where nobody else signs in".into(),
        };
        let mut tokens = AuthManager::new(&secret, production)?;
        // Bind tokens to this app. If another Lyn app runs on the same APP_SECRET (a
        // shared or leaked secret), its token is refused here on the audience check
        // instead of being accepted and mapped onto this app's user by `sub`.
        tokens.audience = cookie.to_string();
        Ok(Self { cookie, tokens, demo: !production })
    }

    pub fn user(&self, req: &Request) -> Option<i64> {
        match req.cookie(self.cookie) {
            None if self.demo => Some(1),
            token => self.tokens.verify_token(token?).ok()?.get("sub")?.as_str()?.parse().ok(),
        }
    }

    /// In a server function: the answer sets the cookie.
    pub fn sign_in(&self, user: i64) -> Result<(), String> {
        let (token, _) = self.tokens.issue_token(&user.to_string(), DAYS * 86_400)?;
        set_rpc_cookie(self.cookie, token, Some((DAYS * 86_400) as i64));
        Ok(())
    }

    /// Clears the cookie and revokes the presented token server-side, so a captured
    /// token cannot be replayed after sign-out while this process runs.
    pub fn sign_out(&self, req: &Request) {
        if let Some(token) = req.cookie(self.cookie) {
            if let Ok(claims) = self.tokens.verify_token(token) {
                if let Some(jti) = claims.get("jti").and_then(|j| j.as_str()) {
                    self.tokens.revocations.revoke(jti);
                }
            }
        }
        set_rpc_cookie(self.cookie, "nobody", Some((DAYS * 86_400) as i64));
    }
}
