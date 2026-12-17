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
        Ok(Self { cookie, tokens: AuthManager::new(&secret, production)?, demo: !production })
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

    pub fn sign_out(&self) {
        set_rpc_cookie(self.cookie, "nobody", Some((DAYS * 86_400) as i64));
    }
}
