//! Zero-dependency OAuth 2.0 PKCE S256 (GitHub, Google, Discord, Microsoft, custom OIDC).
//!
//! Security hardening:
//! - H-03: Requires >= 32 byte signing secret in production.
//! - H-17: Signed state cookie carries explicit purpose `typ: "lyn-oauth-state"` (`OAUTH_STATE_TYPE`),
//!   so an `Auth::issue_token()` token can NEVER pass as an OAuth state cookie.
//! - H-20: State is bound to browser cookie + provider, expires in 10 minutes, single-use (nonce cache),
//!   and ONLY provider-verified emails (`email_verified == true`) are accepted as `OAuthUser.email`.
//! - H-31: Uses `OutboundClient` (timeouts, TLS verification, NO redirect following), and only `https://` (or this machine)
//!   for the addresses that get the client's secret and the token.

use std::collections::BTreeMap;
use std::sync::{Arc, Mutex};

use crate::crypto::{base64url_decode, base64url_encode, ct_eq, hmac_sha256, pkce_s256_challenge, random_base64url};
use crate::http::middleware::now_unix;
use crate::http::outbound::{is_private_way, OutboundClient, OutboundRequest};
use crate::http::request::Request;
use crate::http::response::{CookieOptions, Response};
use crate::http::security::{percent_encode_segment, require_secret};
use crate::json::Json;
use crate::sync::Held;

pub const OAUTH_STATE_TYPE: &str = "lyn-oauth-state";
pub const OAUTH_STATE_COOKIE: &str = "lyn_oauth_state";
pub const OAUTH_STATE_TTL_SECS: u64 = 600; // 10 minutes

#[derive(Clone)]
pub struct OAuthProviderConfig {
    pub name: String,
    pub client_id: String,
    pub client_secret: String,
    pub auth_url: String,
    pub token_url: String,
    pub userinfo_url: String,
    pub redirect_uri: String,
    pub scopes: Vec<String>,
}

impl std::fmt::Debug for OAuthProviderConfig {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "OAuthProviderConfig({}, {})", self.name, self.client_id)
    }
}

impl OAuthProviderConfig {
    pub fn github(client_id: &str, client_secret: &str, redirect_uri: &str) -> Self {
        Self {
            name: "github".into(),
            client_id: client_id.into(),
            client_secret: client_secret.into(),
            auth_url: "https://github.com/login/oauth/authorize".into(),
            token_url: "https://github.com/login/oauth/access_token".into(),
            userinfo_url: "https://api.github.com/user".into(),
            redirect_uri: redirect_uri.into(),
            scopes: vec!["read:user".into(), "user:email".into()],
        }
    }

    pub fn google(client_id: &str, client_secret: &str, redirect_uri: &str) -> Self {
        Self {
            name: "google".into(),
            client_id: client_id.into(),
            client_secret: client_secret.into(),
            auth_url: "https://accounts.google.com/o/oauth2/v2/auth".into(),
            token_url: "https://oauth2.googleapis.com/token".into(),
            userinfo_url: "https://openidconnect.googleapis.com/v1/userinfo".into(),
            redirect_uri: redirect_uri.into(),
            scopes: vec!["openid".into(), "email".into(), "profile".into()],
        }
    }

    pub fn discord(client_id: &str, client_secret: &str, redirect_uri: &str) -> Self {
        Self {
            name: "discord".into(),
            client_id: client_id.into(),
            client_secret: client_secret.into(),
            auth_url: "https://discord.com/api/oauth2/authorize".into(),
            token_url: "https://discord.com/api/oauth2/token".into(),
            userinfo_url: "https://discord.com/api/users/@me".into(),
            redirect_uri: redirect_uri.into(),
            scopes: vec!["identify".into(), "email".into()],
        }
    }

    pub fn microsoft(client_id: &str, client_secret: &str, redirect_uri: &str) -> Self {
        Self {
            name: "microsoft".into(),
            client_id: client_id.into(),
            client_secret: client_secret.into(),
            auth_url: "https://login.microsoftonline.com/common/oauth2/v2.0/authorize".into(),
            token_url: "https://login.microsoftonline.com/common/oauth2/v2.0/token".into(),
            userinfo_url: "https://graph.microsoft.com/oidc/userinfo".into(),
            redirect_uri: redirect_uri.into(),
            scopes: vec!["openid".into(), "email".into(), "profile".into()],
        }
    }
}

#[derive(Debug, Clone)]
pub struct OAuthUser {
    pub provider: String,
    pub id: String,
    /// ONLY populated when provider confirms email is verified (H-20).
    pub email: Option<String>,
    pub name: Option<String>,
    pub avatar: Option<String>,
    pub raw: Json,
}

#[derive(Clone)]
pub struct OAuthClient {
    secret: Vec<u8>,
    outbound: OutboundClient,
    used_states: Arc<Mutex<BTreeMap<String, u64>>>,
    pub secure_cookies: bool,
}

impl OAuthClient {
    pub fn new(state_secret: &str, secure_cookies: bool) -> Result<Self, String> {
        require_secret(state_secret)?;
        Ok(Self {
            secret: state_secret.as_bytes().to_vec(),
            outbound: OutboundClient::new(),
            used_states: Arc::new(Mutex::new(BTreeMap::new())),
            secure_cookies,
        })
    }

    pub fn with_outbound(mut self, outbound: OutboundClient) -> Self {
        self.outbound = outbound;
        self
    }

    /// Starts an OAuth 2.0 PKCE S256 login flow: returns `(authorization_url, signed_state_cookie_value)`.
    pub fn begin_authorize(&self, provider: &OAuthProviderConfig) -> Result<(String, String), String> {
        let state = random_base64url(24).map_err(|e| e.to_string())?;
        let verifier = random_base64url(32).map_err(|e| e.to_string())?;
        let challenge = pkce_s256_challenge(&verifier);
        let exp = now_unix() + OAUTH_STATE_TTL_SECS;

        let mut cookie_payload = Json::object();
        cookie_payload.insert("typ", Json::from(OAUTH_STATE_TYPE));
        cookie_payload.insert("p", Json::from(provider.name.as_str()));
        cookie_payload.insert("s", Json::from(state.as_str()));
        cookie_payload.insert("v", Json::from(verifier.as_str()));
        cookie_payload.insert("exp", Json::Int(exp as i64));

        let payload_b64 = base64url_encode(cookie_payload.to_json_string().as_bytes());
        let sig_b64 = base64url_encode(&hmac_sha256(&self.secret, payload_b64.as_bytes()));
        let signed_cookie = format!("{}.{}", payload_b64, sig_b64);

        let url = format!(
            "{}?response_type=code&client_id={}&redirect_uri={}&scope={}&state={}&code_challenge={}&code_challenge_method=S256",
            provider.auth_url,
            percent_encode_segment(&provider.client_id),
            percent_encode_segment(&provider.redirect_uri),
            percent_encode_segment(&provider.scopes.join(" ")),
            percent_encode_segment(&state),
            percent_encode_segment(&challenge),
        );
        Ok((url, signed_cookie))
    }

    pub fn redirect_response(&self, provider: &OAuthProviderConfig) -> Result<Response, String> {
        let (url, cookie_val) = self.begin_authorize(provider)?;
        let mut res = Response::redirect_external(&url, 302)?;
        let opts = CookieOptions {
            path: "/".to_string(),
            max_age: Some(OAUTH_STATE_TTL_SECS as i64),
            http_only: true,
            secure: self.secure_cookies,
            same_site: "Lax".to_string(),
        };
        res.set_cookie(OAUTH_STATE_COOKIE, &cookie_val, &opts)?;
        Ok(res)
    }

    pub fn clear_state_cookie(&self, res: &mut Response) {
        let opts = CookieOptions {
            path: "/".to_string(),
            max_age: Some(0),
            http_only: true,
            secure: self.secure_cookies,
            same_site: "Lax".to_string(),
        };
        let _ = res.set_cookie(OAUTH_STATE_COOKIE, "", &opts);
    }

    /// Verifies callback `state` against the signed cookie (`typ == lyn-oauth-state`, provider, expiry, single-use)
    /// and returns the PKCE `code_verifier` (H-17, H-20).
    pub fn verify_state_cookie(&self, req: &Request, provider_name: &str, query_state: &str) -> Result<String, String> {
        let cookie = req
            .cookie(OAUTH_STATE_COOKIE)
            .ok_or_else(|| "Missing OAuth state cookie".to_string())?;
        let Some((payload_b64, sig_b64)) = cookie.split_once('.') else {
            return Err("Malformed OAuth state cookie".to_string());
        };
        let expected_sig = base64url_encode(&hmac_sha256(&self.secret, payload_b64.as_bytes()));
        if !ct_eq(sig_b64.as_bytes(), expected_sig.as_bytes()) {
            return Err("Invalid OAuth state cookie signature".to_string());
        }
        let raw = base64url_decode(payload_b64).map_err(|_| "Invalid base64 in OAuth state")?;
        let json = Json::parse(&String::from_utf8_lossy(&raw)).map_err(|_| "Invalid JSON in OAuth state")?;

        // H-17: Purpose check prevents Auth token confusion
        if json.get("typ").and_then(Json::as_str) != Some(OAUTH_STATE_TYPE) {
            return Err("Invalid OAuth state token purpose".to_string());
        }
        if json.get("p").and_then(Json::as_str) != Some(provider_name) {
            return Err("OAuth state provider mismatch".to_string());
        }
        let exp = json.get("exp").and_then(Json::as_i64).unwrap_or(0) as u64;
        let now = now_unix();
        if now > exp {
            return Err("OAuth state expired".to_string());
        }
        let expected_state = json.get("s").and_then(Json::as_str).unwrap_or("");
        if expected_state.is_empty() || !ct_eq(expected_state.as_bytes(), query_state.as_bytes()) {
            return Err("OAuth state parameter mismatch".to_string());
        }

        // H-20: Single-use state replay protection
        let mut used = self.used_states.lock().held();
        used.retain(|_, &mut e| e >= now);
        if used.contains_key(expected_state) {
            return Err("OAuth state already consumed (replay detected)".to_string());
        }
        used.insert(expected_state.to_string(), exp);

        let verifier = json
            .get("v")
            .and_then(Json::as_str)
            .ok_or_else(|| "Missing PKCE verifier in OAuth state".to_string())?;
        Ok(verifier.to_string())
    }

    /// The whole way back: reads `code` and `state` of the provider's redirect, and gives who signed in. The state cookie can
    /// go then: `clear_state_cookie`.
    pub fn callback(&self, provider: &OAuthProviderConfig, req: &Request) -> Result<OAuthUser, String> {
        let get = |k: &str| req.query_param(k).filter(|v| !v.is_empty());
        if let Some(e) = get("error") {
            // (what is in the address can be from anyone, so only a word of it is shown)
            let known = e.len() <= 60 && e.bytes().all(|b| b.is_ascii_alphanumeric() || b == b'_');
            return Err(format!("{} didn't sign you in{}", provider.name, if known { format!(" ({})", e) } else { String::new() }));
        }
        let (Some(code), Some(state)) = (get("code"), get("state")) else { return Err("OAuth callback without code and state".into()) };
        self.exchange_and_fetch_user(provider, req, code, state)
    }

    /// GitHub's profile doesn't say whether an address is confirmed; this list does.
    fn github_email(&self, provider: &OAuthProviderConfig, token: &str) -> Option<String> {
        let req = OutboundRequest::new("GET", format!("{}/emails", provider.userinfo_url)).header("Authorization", format!("Bearer {}", token)).header("Accept", "application/json").header("User-Agent", "Lyn-Rust-OAuth");
        let res = self.outbound.send(&req).ok().filter(|r| r.status == 200)?;
        let list = Json::parse(&res.body_string()).ok()?;
        let yes = |e: &Json, k: &str| e.get(k).and_then(Json::as_bool) == Some(true);
        list.as_array()?.iter().find(|e| yes(e, "primary") && yes(e, "verified"))?.get("email")?.as_str().map(str::to_string)
    }

    /// Exchanges authorization code + PKCE verifier for tokens and fetches the verified user profile (H-20, H-31).
    pub fn exchange_and_fetch_user(
        &self,
        provider: &OAuthProviderConfig,
        req: &Request,
        code: &str,
        state: &str,
    ) -> Result<OAuthUser, String> {
        if !is_private_way(&provider.token_url) || !is_private_way(&provider.userinfo_url) {
            return Err(format!("The addresses of {} have to start with https://", provider.name));
        }
        let verifier = self.verify_state_cookie(req, &provider.name, state)?;
        let body = format!(
            "grant_type=authorization_code&code={}&redirect_uri={}&client_id={}&client_secret={}&code_verifier={}",
            percent_encode_segment(code),
            percent_encode_segment(&provider.redirect_uri),
            percent_encode_segment(&provider.client_id),
            percent_encode_segment(&provider.client_secret),
            percent_encode_segment(&verifier),
        );
        let token_req = OutboundRequest::new("POST", &provider.token_url)
            .header("Content-Type", "application/x-www-form-urlencoded")
            .header("Accept", "application/json")
            .body(body.into_bytes());
        let token_res = self.outbound.send(&token_req)?;
        if token_res.status < 200 || token_res.status >= 300 {
            return Err(format!("OAuth token exchange failed (HTTP {})", token_res.status));
        }
        let token_json = Json::parse(&token_res.body_string()).map_err(|_| "Invalid OAuth token JSON")?;
        let access_token = token_json
            .get("access_token")
            .and_then(Json::as_str)
            .ok_or_else(|| "OAuth response missing access_token".to_string())?;

        let user_req = OutboundRequest::new("GET", &provider.userinfo_url)
            .header("Authorization", format!("Bearer {}", access_token))
            .header("Accept", "application/json")
            .header("User-Agent", "Lyn-Rust-OAuth");
        let user_res = self.outbound.send(&user_req)?;
        if user_res.status < 200 || user_res.status >= 300 {
            return Err(format!("OAuth userinfo fetch failed (HTTP {})", user_res.status));
        }
        let raw = Json::parse(&user_res.body_string()).map_err(|_| "Invalid OAuth userinfo JSON")?;
        let id = id_of(&raw).ok_or_else(|| "OAuth profile missing subject/id".to_string())?;

        // H-20: Only accept email when explicitly verified by provider!
        let verified = raw
            .get("email_verified")
            .or_else(|| raw.get("verified"))
            .and_then(Json::as_bool)
            .unwrap_or(false);
        let email = if verified {
            raw.get("email").and_then(Json::as_str).map(ToString::to_string)
        } else if provider.name == "github" {
            self.github_email(provider, access_token)
        } else {
            None
        };
        let name = raw
            .get("name")
            .or_else(|| raw.get("login"))
            .or_else(|| raw.get("username"))
            .and_then(Json::as_str)
            .map(ToString::to_string);
        let avatar = raw
            .get("picture")
            .or_else(|| raw.get("avatar_url"))
            .and_then(Json::as_str)
            .map(ToString::to_string);

        Ok(OAuthUser {
            provider: provider.name.clone(),
            id,
            email,
            name,
            avatar,
            raw,
        })
    }
}

/// The id of a profile: its `sub`, else its `id`. It is a text or a whole number, and nothing else: everybody whose profile
/// says `{}` there, or a number with more digits than were read, would be the same user.
fn id_of(profile: &Json) -> Option<String> {
    match ["sub", "id"].iter().filter_map(|k| profile.get(k)).find(|v| !v.is_null())? {
        Json::Int(n) => Some(n.to_string()),
        v => v.as_str().filter(|s| !s.trim().is_empty()).map(str::to_string),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::http::outbound::OutboundResponse;

    #[test]
    fn a_profile_without_an_id_is_nobody() {
        let provider = OAuthProviderConfig::google("cid", "csec", "https://app.test/cb");
        let user = |profile: &'static str| {
            let mock = OutboundClient::with_mock(move |req| {
                let body = if req.url.contains("token") { r#"{"access_token":"tok"}"# } else { profile };
                Ok(OutboundResponse { status: 200, headers: vec![], body: body.as_bytes().to_vec() })
            });
            let oauth = OAuthClient::new("0123456789abcdef0123456789abcdef", true).unwrap().with_outbound(mock);
            let (url, cookie) = oauth.begin_authorize(&provider).unwrap();
            let mut req = Request::new("GET", "/cb");
            req.set_header("Cookie", format!("{OAUTH_STATE_COOKIE}={cookie}"));
            oauth.exchange_and_fetch_user(&provider, &req, "code", url.split("state=").nth(1).unwrap().split('&').next().unwrap()).map(|u| u.id)
        };
        for (profile, id) in [
            (r#"{"sub":"u42"}"#, "u42"), (r#"{"id":9007199254740993}"#, "9007199254740993"), (r#"{"sub":null,"id":-7}"#, "-7"), (r#"{"sub":" é ","id":1}"#, " é "), (r#"{"id":0}"#, "0"),
        ] {
            assert_eq!(user(profile).as_deref(), Ok(id), "{profile}");
        }
        for profile in [
            "{}", r#"{"id":null}"#, r#"{"sub":""}"#, r#"{"sub":" "}"#, r#"{"sub":[]}"#, r#"{"sub":{},"id":1}"#, r#"{"id":[1]}"#, r#"{"id":true}"#, r#"{"id":false}"#, r#"{"id":1.5}"#,
            r#"{"id":18446744073709551615}"#, r#"{"id":1e3}"#, "[]", "null", "7",
        ] {
            assert_eq!(user(profile), Err("OAuth profile missing subject/id".into()), "{profile}");
        }
    }

    #[test]
    fn oauth_enforces_state_purpose_single_use_and_verified_email() {
        let secret = "0123456789abcdef0123456789abcdef";
        let mock = OutboundClient::with_mock(|req| {
            if req.url.contains("token") {
                Ok(OutboundResponse {
                    status: 200,
                    headers: vec![],
                    body: br#"{"access_token":"tok_123"}"#.to_vec(),
                })
            } else {
                // Unverified email must NOT populate OAuthUser.email (H-20)
                Ok(OutboundResponse {
                    status: 200,
                    headers: vec![],
                    body: br#"{"sub":"u42","email":"unverified@evil.test","email_verified":false,"name":"Eve"}"#.to_vec(),
                })
            }
        });
        let oauth = OAuthClient::new(secret, true).unwrap().with_outbound(mock);
        let provider = OAuthProviderConfig::google("cid", "csec", "https://app.test/cb");
        let (url, cookie) = oauth.begin_authorize(&provider).unwrap();
        let state = url.split("state=").nth(1).unwrap().split('&').next().unwrap();

        let mut req = Request::new("GET", "/cb");
        req.set_header("Cookie", format!("{}={}", OAUTH_STATE_COOKIE, cookie));
        let user = oauth.exchange_and_fetch_user(&provider, &req, "code1", state).unwrap();
        assert_eq!(user.id, "u42");
        assert!(user.email.is_none()); // unverified email discarded!

        // Replay of same state fails (H-20)
        assert!(oauth.exchange_and_fetch_user(&provider, &req, "code1", state).is_err());

        // Auth token carrying `p`/`s` without `typ: lyn-oauth-state` is rejected (H-17)
        let mut fake = Json::object();
        fake.insert("typ", Json::from("lyn-auth"));
        fake.insert("p", Json::from("google"));
        fake.insert("s", Json::from("abc"));
        fake.insert("v", Json::from("ver"));
        fake.insert("exp", Json::Int((now_unix() + 600) as i64));
        let b64 = base64url_encode(fake.to_json_string().as_bytes());
        let sig = base64url_encode(&hmac_sha256(secret.as_bytes(), b64.as_bytes()));
        let mut forged = Request::new("GET", "/cb");
        forged.set_header("Cookie", format!("{}={}.{}", OAUTH_STATE_COOKIE, b64, sig));
        assert!(oauth.verify_state_cookie(&forged, "google", "abc").is_err());
    }
}
