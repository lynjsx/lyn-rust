//! `.env` loader, process-env resolution, explicit production detection (H-02),
//! secret strength checks (H-03), secret masking for Studio, and dot-notation `Config`.

use std::collections::BTreeMap;
use std::fs;
use std::path::Path;
use std::sync::atomic::{AtomicBool, Ordering};

use crate::json::Json;

pub const MIN_SECRET_LEN: usize = 32;

/// Whether this is a program that `lynrs build` made.
pub(crate) static BUILT: AtomicBool = AtomicBool::new(false);

#[derive(Debug, Clone, Default)]
pub struct Env {
    vars: BTreeMap<String, String>,
    /// Why the file couldn't be read, when there is one
    unreadable: Option<String>,
}

impl Env {
    pub fn new() -> Self {
        Self::default()
    }

    /// Loads `.env` from `path`, if there is one. One that is there and can't be read counts as production, as nobody
    /// knows what it says: [`Env::readable`] gives the reason, and an app doesn't start with it.
    pub fn load_file(path: impl AsRef<Path>) -> Self {
        let mut env = Self::new();
        let path = path.as_ref();
        let text = match fs::read(path) {
            Ok(bytes) => text_of(&bytes),
            // (a link to nowhere is there, and says nothing)
            Err(e) if e.kind() == std::io::ErrorKind::NotFound && fs::symlink_metadata(path).is_err() => return env,
            Err(e) => Err(e.to_string()),
        };
        match text {
            Ok(text) => env.parse_str(&text),
            Err(why) => env.unreadable = Some(format!("{}: can't be read: {}", path.file_name().unwrap_or(path.as_os_str()).to_string_lossy(), why)),
        }
        env
    }

    /// The settings, or why their file couldn't be read.
    pub fn readable(self) -> Result<Self, String> {
        match self.unreadable {
            Some(why) => Err(why),
            None => Ok(self),
        }
    }

    pub fn parse_str(&mut self, content: &str) {
        let content = content.strip_prefix('\u{feff}').unwrap_or(content);
        for raw_line in content.split(['\n', '\r']) {
            let line = raw_line.trim();
            if line.is_empty() || line.starts_with('#') {
                continue;
            }
            let line = line.strip_prefix("export").filter(|l| l.starts_with([' ', '\t'])).map(str::trim).unwrap_or(line);
            let Some(eq) = line.find('=') else { continue };
            let key = line[..eq].trim();
            if key.is_empty() {
                continue;
            }
            let val = parse_env_value(&line[eq + 1..], &self.vars);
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

    /// Explicit production detection (H-02): what `LYN_ENV` says, or else `APP_ENV`. `development`, `dev`, `local`, `test`
    /// and `testing` are development, and every other name is production, as is a `.env` that can't be read. Nothing at
    /// all is development.
    ///
    /// In a program that `lynrs build` made, nothing at all is production: it runs on a server, and the way in to Studio and
    /// the Admin Console stands open in development.
    pub fn is_production(&self) -> bool {
        self.is_production_beside(of_process)
    }

    fn is_production_beside(&self, process: impl Fn(&str) -> Option<String>) -> bool {
        self.unreadable.is_some() || self.mode(process).map_or_else(|| BUILT.load(Ordering::Relaxed), |(_, v)| is_production_value(&v))
    }

    /// The variable that says where the app runs, with its value.
    fn mode(&self, process: impl Fn(&str) -> Option<String>) -> Option<(&'static str, String)> {
        // (an empty one says nothing: that of the process doesn't hide the one in the file)
        let said = |key: &'static str| process(key).into_iter().chain(self.vars.get(key).cloned()).find(|v| !v.trim().is_empty()).map(|v| (key, v));
        said("LYN_ENV").or_else(|| said("APP_ENV"))
    }

    /// What to say when the file can't be read, or the name of the environment isn't one that Lyn knows.
    pub(crate) fn notice(&self) -> Option<String> {
        if self.unreadable.is_some() {
            return self.unreadable.clone();
        }
        let (key, v) = self.mode(of_process)?;
        let v = v.trim();
        (is_production_value(v) && !is_one_of(v, PRODUCTION)).then(|| format!("{key}={v:?} is no environment that Lyn knows, so it counts as production. Development is: {}", DEVELOPMENT.join(", ")))
    }

    /// Whether it is production only as this is a built program.
    pub(crate) fn is_production_by_itself(&self) -> bool {
        self.is_production() && self.unreadable.is_none() && self.mode(of_process).is_none()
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

const PRODUCTION: &[&str] = &["production", "prod"];
const DEVELOPMENT: &[&str] = &["development", "dev", "local", "test", "testing"];

fn is_one_of(v: &str, names: &[&str]) -> bool {
    names.iter().any(|n| v.trim().eq_ignore_ascii_case(n))
}

/// Whether an environment of this name is production: also one that Lyn doesn't know.
pub fn is_production_value(v: &str) -> bool {
    !v.trim().is_empty() && !is_one_of(v, DEVELOPMENT)
}

/// A variable of the process. (One that isn't UTF-8 is set too: it must not look like none.)
fn of_process(key: &str) -> Option<String> {
    std::env::var_os(key).map(|v| v.to_string_lossy().into_owned())
}

/// The text of a file, whatever wrote it: UTF-8, UTF-16 with its mark, or lines in Latin-1.
fn text_of(bytes: &[u8]) -> Result<String, String> {
    let wide = |of: fn([u8; 2]) -> u16| String::from_utf16(&bytes[2..].chunks(2).map(|b| of([b[0], *b.get(1).unwrap_or(&0)])).collect::<Vec<_>>());
    let text = match bytes {
        [0xff, 0xfe, ..] => wide(u16::from_le_bytes).map_err(|e| e.to_string())?,
        [0xfe, 0xff, ..] => wide(u16::from_be_bytes).map_err(|e| e.to_string())?,
        // (a line that isn't UTF-8 is read as Latin-1 whole: nothing in it is lost)
        _ => bytes.split_inclusive(|b| *b == b'\n').map(|l| std::str::from_utf8(l).map_or_else(|_| l.iter().map(|b| *b as char).collect(), str::to_string)).collect(),
    };
    if text.contains('\0') { Err("it isn't text".into()) } else { Ok(text) }
}

/// What is between the quote at the start of `raw` and the one that closes it.
fn quoted(raw: &str, quote: char) -> Option<&str> {
    let inner = raw.strip_prefix(quote)?;
    let mut escaped = false;
    let end = inner.char_indices().find(|(_, c)| {
        let ends = *c == quote && !escaped;
        escaped = *c == '\\' && !escaped && quote == '"';
        ends
    });
    // (a folder of Windows may end with a \)
    end.map(|(i, _)| &inner[..i]).or_else(|| inner.strip_suffix(quote))
}

/// The value after the `=`, which may have a comment behind it.
fn parse_env_value(rest: &str, existing: &BTreeMap<String, String>) -> String {
    let raw = rest.trim();
    if let Some(inner) = quoted(raw, '"') {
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
                    None => out.push('\\'),
                }
            } else {
                out.push(c);
            }
        }
        expand_vars(&out, existing)
    } else if let Some(inner) = quoted(raw, '\'') {
        inner.to_string()
    } else {
        // A # begins a comment after white space; in `#fff` it is part of the value
        let comment = rest.match_indices('#').map(|(i, _)| i).find(|i| rest[..*i].ends_with(char::is_whitespace));
        expand_vars(rest[..comment.unwrap_or(rest.len())].trim(), existing)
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
    if !matches!(target, Json::Object(_)) {
        *target = Json::object();
    }
    if parts.len() == 1 {
        target.insert(parts[0], value);
        return;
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
        assert!(["", " ", "development", " Dev ", "local", "TEST", "testing"].iter().all(|v| !is_production_value(v)));
        assert!(["staging", "\"production", "prodution", "live"].iter().all(|v| is_production_value(v)), "a name that isn't known");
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
            ("LYN_ENV=local", "LYN_ENV=production\nAPP_ENV=production", false),
            ("APP_ENV=production", "LYN_ENV=dev", false),
            ("APP_ENV=development", "LYN_ENV=staging", true),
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

    /// However a file writes it, what it says about production counts, and no value is cut or changed.
    #[test]
    fn values_with_comments_and_quotes() {
        let of = |text: &str| {
            let mut e = Env::new();
            e.parse_str(text);
            e.get_local("A").map(str::to_string)
        };
        for (line, value) in [
            ("A=\"production\" # live", "production"),
            ("A='production' # live", "production"),
            ("A=\"production\"# x", "production"),
            ("A=production\t# live", "production"),
            ("\u{feff}A=production", "production"),
            ("export\tA=production", "production"),
            ("# one\rA=production\r# two", "production"),
            ("A=\"a # b\" # c", "a # b"),
            ("A='a # b' # c", "a # b"),
            ("A=\"\" # none", ""),
            ("A= # none", ""),
            ("A=", ""),
            ("A=#fff", "#fff"),
            ("A=a#b", "a#b"),
            ("A=a\u{a0}# b", "a"),
            ("A=\"a \\\"b\\\" # c\" # d", "a \"b\" # c"),
            ("A='it\\' # c", "it\\"),
            ("A=\"C:\\dir\\\"", "C:\\dir\\"),
            ("A=\"open", "\"open"),
            ("A=\"", "\""),
            ("A='", "'"),
            ("A=\"é\"", "é"),
        ] {
            assert_eq!(of(line).as_deref(), Some(value), "{line:?}");
        }
        assert_eq!(of("exported=1\nB=2"), None);
    }

    /// A file that is there and says nothing isn't "development": the reason is told, and it counts as production.
    #[test]
    fn a_file_that_cant_be_read() {
        let dir = crate::temp::Temp::new("lyn env");
        let file = dir.join(".env");
        assert!(!Env::load_file(&file).is_production() && Env::load_file(&file).readable().is_ok(), "none at all");
        let wide = |mark: [u8; 2], of: fn(u16) -> [u8; 2]| mark.into_iter().chain("A=é\r\nAPP_ENV=production\r\n".encode_utf16().flat_map(of)).collect::<Vec<u8>>();
        for (bytes, a) in [
            (b"A=Caf\xe9\nAPP_ENV=production\n".to_vec(), "Café"),
            (b"APP_ENV=production # caf\xe9\nA=caf\xe9".to_vec(), "café"),
            (wide([0xff, 0xfe], u16::to_le_bytes), "é"),
            (wide([0xfe, 0xff], u16::to_be_bytes), "é"),
        ] {
            fs::write(&file, &bytes).unwrap();
            let e = Env::load_file(&file).readable().unwrap();
            assert_eq!((e.get_local("A"), e.get_local("APP_ENV")), (Some(a), Some("production")), "{bytes:?}");
        }
        let closed = |says: &str| {
            let e = Env::load_file(&file);
            assert!(e.is_production(), "{says}");
            assert_eq!(e.notice(), e.clone().readable().err());
            assert!(e.clone().readable().unwrap_err().starts_with(".env: can't be read: "), "{e:?}");
        };
        fs::write(&file, "A=1\nAPP_ENV=dev".encode_utf16().flat_map(u16::to_le_bytes).collect::<Vec<u8>>()).unwrap();
        closed("UTF-16 without its mark");
        fs::write(&file, [0xff, 0xfe, 0x00, 0xd8]).unwrap();
        closed("half a character");
        fs::remove_file(&file).unwrap();
        fs::create_dir(&file).unwrap();
        closed("a folder");
        fs::remove_dir(&file).unwrap();
        #[cfg(unix)]
        {
            std::os::unix::fs::symlink(dir.join("nowhere"), &file).unwrap();
            closed("a link to nowhere");
        }
    }

    #[test]
    fn a_name_that_isnt_known_is_said() {
        let mut e = Env::new();
        for (value, said) in [("staging", true), ("\"production", true), ("Production", false), ("prod", false), ("testing", false), ("", false)] {
            e.set("LYN_ENV", value);
            assert_eq!(e.notice().is_some_and(|w| w.contains(&format!("LYN_ENV={value:?}")) && w.contains("production")), said, "{value}");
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

    /// Settings of the app's own, by names with dots.
    #[test]
    fn settings_by_their_path() {
        let mut c = Config::from_json(Json::parse(r#"{"mail":{"from":"tea@example.com","port":25},"name":"Tea"}"#).unwrap());
        assert_eq!((c.get_str("mail.from", ""), c.get_str("mail.port", "none"), c.get_str("mail.to.name", "nobody")), ("tea@example.com".into(), "none".into(), "nobody".into()));
        c.set("mail.port", Json::Int(587));
        c.set("mail.to.name", Json::from("Ann"));
        c.set("name.short", Json::from("T")); // (a value gives way to a group)
        assert_eq!(c.get("mail").unwrap().to_json_string(), r#"{"from":"tea@example.com","port":587,"to":{"name":"Ann"}}"#);
        assert_eq!((c.get_str("name.short", ""), c.get("name").unwrap().to_json_string(), c.get("mail.from.x")), ("T".into(), r#"{"short":"T"}"#.into(), None));
    }

    /// What stands in quotes, and values that name others.
    #[test]
    fn values_with_marks_and_names() {
        let mut env = Env::new();
        env.parse_str("A=\"one\\ntwo\\t\\\"three\\\" \\\\ \\d\"\nB='${A} \\n'\nLYN_TEST_C=${LYN_TEST_B:-x}-${LYN_TEST_NOBODY}-${unclosed\nLYN_TEST_D=${LYN_TEST_C}$\nE=\"\"\nF=${E:-empty}");
        let is = |k: &str, v: &str| assert_eq!(env.get_local(k), Some(v), "{k}");
        is("A", "one\ntwo\t\"three\" \\ \\d");
        is("B", "${A} \\n");
        is("LYN_TEST_C", "x--${unclosed");
        is("LYN_TEST_D", "x--${unclosed$");
        is("F", "empty");
    }
}
