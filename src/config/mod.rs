//! `.env` loader, process-env resolution, explicit production detection (H-02),
//! secret strength checks (H-03), secret masking for Studio, and dot-notation `Config`.

use std::collections::BTreeMap;
use std::fs;
use std::path::Path;

use crate::json::Json;

pub const MIN_SECRET_LEN: usize = 32;

#[derive(Debug, Clone, Default)]
pub struct Env {
    vars: BTreeMap<String, String>,
}

impl Env {
    pub fn new() -> Self {
        Self::default()
    }

    /// Loads `.env` from `path` (if it exists). Does not overwrite already-loaded entries unless `override_existing` is true.
    pub fn load_file(path: impl AsRef<Path>) -> Self {
        let mut env = Self::new();
        if let Ok(content) = fs::read_to_string(path) {
            env.parse_str(&content);
        }
        env
    }

    pub fn parse_str(&mut self, content: &str) {
        for raw_line in content.lines() {
            let line = raw_line.trim();
            if line.is_empty() || line.starts_with('#') {
                continue;
            }
            let line = line.strip_prefix("export ").map(str::trim).unwrap_or(line);
            let Some(eq) = line.find('=') else { continue };
            let key = line[..eq].trim();
            if key.is_empty() {
                continue;
            }
            let raw_val = line[eq + 1..].trim();
            let val = parse_env_value(raw_val, &self.vars);
            self.vars.insert(key.to_string(), val);
        }
    }

    pub fn set(&mut self, key: impl Into<String>, val: impl Into<String>) {
        self.vars.insert(key.into(), val.into());
    }

    /// Reads process environment first, then `.env` values.
    pub fn get(&self, key: &str) -> Option<String> {
        if let Ok(v) = std::env::var(key) {
            return Some(v);
        }
        self.vars.get(key).cloned()
    }

    /// Reads strictly from the loaded `.env` map (useful in deterministic tests).
    pub fn get_local(&self, key: &str) -> Option<&str> {
        self.vars.get(key).map(String::as_str)
    }

    pub fn get_or(&self, key: &str, default: &str) -> String {
        self.get(key).unwrap_or_else(|| default.to_string())
    }

    pub fn get_bool(&self, key: &str, default: bool) -> bool {
        match self.get(key) {
            Some(v) => matches!(v.trim().to_ascii_lowercase().as_str(), "1" | "true" | "yes" | "on"),
            None => default,
        }
    }

    /// Explicit production detection (H-02): checks `LYN_ENV` first, then `APP_ENV`, for `production` or `prod`.
    /// Note: setting `LYN_ENV=staging` overrides `APP_ENV=production`, matching Lyn PHP's `Env::isProduction()`.
    pub fn is_production(&self) -> bool {
        self.is_production_beside(|key| std::env::var(key).ok())
    }

    fn is_production_beside(&self, process: impl Fn(&str) -> Option<String>) -> bool {
        // (an empty one says nothing: that of the process doesn't hide the one in the file)
        let said = |key: &str| process(key).into_iter().chain(self.vars.get(key).cloned()).find(|v| !v.trim().is_empty());
        said("LYN_ENV").or_else(|| said("APP_ENV")).is_some_and(|v| is_production_value(v.trim()))
    }

    /// Checks process environment only for production mode (H-02).
    pub fn process_is_production() -> bool {
        Self::new().is_production()
    }

    /// What the app signs with: `APP_KEY`, or `APP_SECRET` as older projects call it.
    pub fn app_key(&self) -> Option<String> {
        ["APP_KEY", "APP_SECRET"].iter().find_map(|k| self.get(k).filter(|v| !v.is_empty()))
    }

    /// Verifies that a signing/encryption secret is non-empty and >= 32 bytes in production (H-03).
    pub fn check_secret(secret: &str, production: bool) -> Result<(), String> {
        if secret.is_empty() {
            return Err("Signing secret is not configured".to_string());
        }
        if production && secret.len() < MIN_SECRET_LEN {
            return Err(format!(
                "Signing secret must be at least {} bytes in production (got {})",
                MIN_SECRET_LEN,
                secret.len()
            ));
        }
        if production && secret.bytes().all(|b| b == secret.as_bytes()[0]) {
            return Err("Signing secret is one character repeated: make one with `lynrs service:keygen`".to_string());
        }
        Ok(())
    }

    /// Always requires >= 32 bytes regardless of environment (strict mode for constructors).
    pub fn require_strong_secret(secret: &str) -> Result<(), String> {
        if secret.len() < MIN_SECRET_LEN {
            return Err(format!(
                "Secret must be at least {} bytes (got {})",
                MIN_SECRET_LEN,
                secret.len()
            ));
        }
        Ok(())
    }

    /// Returns masked `.env` entries for Lyn Studio Overview (redacts secrets, keys, tokens, passwords, DSNs).
    pub fn masked(&self) -> Vec<(String, String)> {
        self.vars
            .iter()
            .map(|(k, v)| {
                let shown = if is_secret_key(k) && !v.is_empty() { "••••••••".to_string() } else { v.clone() };
                (k.clone(), shown)
            })
            .collect()
    }

    /// The `.env` entries for Studio's view: a secret's value has its middle hidden (`sk_l••••••••3f9a`), and the
    /// `bool` says so. The full value is only sent when asked for, through [`Env::get_local`].
    pub fn partly_masked(&self) -> Vec<(String, String, bool)> {
        self.vars
            .iter()
            .map(|(k, v)| {
                let secret = is_secret_key(k) && !v.is_empty();
                (k.clone(), if secret { mask_middle(v) } else { v.clone() }, secret)
            })
            .collect()
    }

    pub fn iter(&self) -> impl Iterator<Item = (&String, &String)> {
        self.vars.iter()
    }
}

/// Whether the value of this `.env` key is a secret that Studio hides.
pub fn is_secret_key(key: &str) -> bool {
    let upper = key.to_ascii_uppercase();
    ["SECRET", "KEY", "PASS", "TOKEN", "AUTH", "PRIVATE", "CREDENTIAL", "DSN", "COOKIE"].iter().any(|w| upper.contains(w))
}

/// Hides the middle of a value, keeping a few characters at each end so two values can be told apart. Values under 8
/// characters are hidden whole, so the ends never give most of them away. Counts characters, not bytes.
pub fn mask_middle(value: &str) -> String {
    let chars: Vec<char> = value.chars().collect();
    let n = chars.len();
    if n < 8 {
        return "••••••••".to_string();
    }
    let keep = if n >= 16 { 4 } else { 2 };
    let start: String = chars[..keep].iter().collect();
    let end: String = chars[n - keep..].iter().collect();
    format!("{start}••••••••{end}")
}

pub fn is_production_value(v: &str) -> bool {
    let lower = v.trim().to_ascii_lowercase();
    lower == "production" || lower == "prod"
}

fn parse_env_value(raw: &str, existing: &BTreeMap<String, String>) -> String {
    if raw.len() >= 2 && raw.starts_with('"') && raw.ends_with('"') {
        let inner = &raw[1..raw.len() - 1];
        let mut out = String::with_capacity(inner.len());
        let mut chars = inner.chars();
        while let Some(c) = chars.next() {
            if c == '\\' {
                match chars.next() {
                    Some('n') => out.push('\n'),
                    Some('r') => out.push('\r'),
                    Some('t') => out.push('\t'),
                    Some('"') => out.push('"'),
                    Some('\\') => out.push('\\'),
                    Some(other) => {
                        out.push('\\');
                        out.push(other);
                    }
                    None => {}
                }
            } else {
                out.push(c);
            }
        }
        expand_vars(&out, existing)
    } else if raw.len() >= 2 && raw.starts_with('\'') && raw.ends_with('\'') {
        raw[1..raw.len() - 1].to_string()
    } else {
        // Strip inline comments preceded by whitespace
        let stripped = if let Some(idx) = raw.find(" #") {
            raw[..idx].trim_end()
        } else {
            raw
        };
        expand_vars(stripped, existing)
    }
}

fn expand_vars(input: &str, existing: &BTreeMap<String, String>) -> String {
    let mut out = String::with_capacity(input.len());
    let bytes = input.as_bytes();
    let mut i = 0;
    while i < bytes.len() {
        if bytes[i] == b'$' && i + 1 < bytes.len() && bytes[i + 1] == b'{' {
            if let Some(close) = input[i + 2..].find('}') {
                let expr = &input[i + 2..i + 2 + close];
                let (name, default) = if let Some(pos) = expr.find(":-") {
                    (&expr[..pos], Some(&expr[pos + 2..]))
                } else {
                    (expr, None)
                };
                let resolved = std::env::var(name)
                    .ok()
                    .or_else(|| existing.get(name).cloned())
                    .filter(|s| !s.is_empty())
                    .or_else(|| default.map(ToString::to_string))
                    .unwrap_or_default();
                out.push_str(&resolved);
                i = i + 2 + close + 1;
                continue;
            }
        }
        let ch = input[i..].chars().next().unwrap();
        out.push(ch);
        i += ch.len_utf8();
    }
    out
}

/// Hierarchical dot-notation application config store.
#[derive(Debug, Clone)]
pub struct Config {
    root: Json,
}

impl Default for Config {
    fn default() -> Self {
        Self::new()
    }
}

impl Config {
    pub fn new() -> Self {
        Self { root: Json::object() }
    }

    pub fn from_json(root: Json) -> Self {
        Self { root }
    }

    pub fn set(&mut self, dotted_key: &str, value: Json) {
        let parts: Vec<&str> = dotted_key.split('.').collect();
        set_nested(&mut self.root, &parts, value);
    }

    pub fn get(&self, dotted_key: &str) -> Option<&Json> {
        let mut cur = &self.root;
        for part in dotted_key.split('.') {
            cur = cur.get(part)?;
        }
        Some(cur)
    }

    pub fn get_str(&self, dotted_key: &str, default: &str) -> String {
        self.get(dotted_key)
            .and_then(Json::as_str)
            .unwrap_or(default)
            .to_string()
    }
}

fn set_nested(target: &mut Json, parts: &[&str], value: Json) {
    if parts.is_empty() {
        return;
    }
    if parts.len() == 1 {
        target.insert(parts[0], value);
        return;
    }
    if !matches!(target, Json::Object(_)) {
        *target = Json::object();
    }
    if target.get(parts[0]).is_none() {
        target.insert(parts[0], Json::object());
    }
    if let Some(child) = target.get_mut(parts[0]) {
        set_nested(child, &parts[1..], value);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn env_parsing_expansion_and_masking() {
        let mut env = Env::new();
        env.parse_str(
            r#"
# comment
APP_NAME="Lyn Rust"
APP_SECRET=0123456789abcdef0123456789abcdef
PORT=${UNSET_PORT:-8080}
DB_URL="sqlite://${APP_NAME}.db"
"#,
        );
        assert_eq!(env.get_local("APP_NAME"), Some("Lyn Rust"));
        assert_eq!(env.get_local("PORT"), Some("8080"));
        assert_eq!(env.get_local("DB_URL"), Some("sqlite://Lyn Rust.db"));
        let masked: BTreeMap<_, _> = env.masked().into_iter().collect();
        assert_eq!(masked.get("APP_SECRET").map(String::as_str), Some("••••••••"));
        assert_eq!(masked.get("APP_NAME").map(String::as_str), Some("Lyn Rust"));

        // Studio's view hides only the middle of a secret, and short values whole
        assert_eq!(mask_middle("sk_live_0123456789abcdef3f9a"), "sk_l••••••••3f9a");
        assert_eq!(mask_middle("abcdefxyyz"), "ab••••••••yz");
        assert_eq!(mask_middle("short"), "••••••••");
        assert_eq!(mask_middle("ééabcdefüü"), "éé••••••••üü", "multibyte characters are not cut");
        assert_eq!(mask_middle("ééééééé"), "••••••••", "7 characters, 14 bytes: hidden whole");
        let rows: BTreeMap<_, _> = env.partly_masked().into_iter().map(|(k, v, m)| (k, (v, m))).collect();
        assert_eq!(rows["APP_SECRET"], ("0123••••••••cdef".to_string(), true));
        assert_eq!(rows["APP_NAME"], ("Lyn Rust".to_string(), false));
        assert_eq!(env.get_local("PATH"), None, "only .env values, not the process environment");
    }

    #[test]
    fn production_and_secret_checks() {
        assert!(is_production_value("production"));
        assert!(is_production_value("PROD"));
        assert!(!is_production_value("staging"));
        assert!(Env::check_secret("short", true).is_err());
        assert!(Env::check_secret("0123456789abcdef0123456789abcdef", true).is_ok());
        // Where the process and the file differ, an empty variable is none
        for (process, file, production) in [
            ("", "", false),
            ("", "LYN_ENV=production", true),
            ("LYN_ENV=", "LYN_ENV=production", true),
            ("LYN_ENV=", "APP_ENV=production", true),
            ("LYN_ENV= ", "LYN_ENV=\nAPP_ENV=Prod", true),
            ("APP_ENV=", "APP_ENV=production", true),
            ("LYN_ENV=staging", "LYN_ENV=production\nAPP_ENV=production", false),
            ("APP_ENV=production", "LYN_ENV=staging", false),
            ("APP_ENV=development", "APP_ENV=production", false),
            ("APP_ENV=production", "APP_ENV=development", true),
        ] {
            let read = |text: &str| {
                let mut e = Env::new();
                e.parse_str(text);
                e
            };
            let of_process = read(process);
            assert_eq!(read(file).is_production_beside(|k| of_process.get_local(k).map(str::to_string)), production, "{process:?} beside {file:?}");
        }
    }

    #[test]
    fn config_dot_notation() {
        let mut cfg = Config::new();
        cfg.set("app.name", Json::from("SprintFlow"));
        cfg.set("db.pool.max", Json::Int(16));
        assert_eq!(cfg.get_str("app.name", ""), "SprintFlow");
        assert_eq!(cfg.get("db.pool.max").and_then(Json::as_i64), Some(16));
    }
}
