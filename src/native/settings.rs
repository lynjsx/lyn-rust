//! `lyn.json`, read strictly: an app must not start without its setup because of a comma too many.

use std::collections::BTreeSet;
use std::fs;
use std::path::Path;
use std::sync::Mutex;

use crate::compiler::diagnostics::loc_at;
use crate::compiler::{Diagnostic, DiagnosticSeverity};
use crate::compiler::project::LynConfig;
use crate::config::Env;
use crate::json::{Json, JsonError};

const KEYS: &[&str] = &["name", "sources", "pages", "components", "public", "cache", "navigation", "bootstrap", "database", "migrations", "port", "rpc_path"];

/// The settings of the project in `dir` (the defaults when it has no lyn.json), or what is wrong with them.
pub fn load(dir: &Path) -> Result<LynConfig, Diagnostic> {
    match fs::read(dir.join("lyn.json")) {
        Ok(b) => match String::from_utf8(b) {
            Ok(text) => check(&text)?,
            Err(_) => return Err(problem("", 0, "it isn't UTF-8 text".into())),
        },
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => {}
        Err(e) => return Err(problem("", 0, e.to_string())),
    }
    Ok(LynConfig::load(dir))
}

/// The same, with the error as a line of text.
pub fn load_or_say(dir: &Path) -> Result<LynConfig, String> {
    load(dir).map_err(|d| super::run::show(&d))
}

/// Says once what has another name by now: the old one works too.
pub fn say_notices(config: &LynConfig, env: &Env) {
    static SAID: Mutex<BTreeSet<String>> = Mutex::new(BTreeSet::new());
    let old_key = env.get("APP_SECRET").is_some_and(|v| !v.is_empty()) && env.get("APP_KEY").is_none_or(|v| v.is_empty());
    let more = old_key.then(|| "APP_SECRET is now APP_KEY in .env (both work)".to_string());
    for n in config.notices.iter().cloned().chain(more) {
        if SAID.lock().unwrap_or_else(|e| e.into_inner()).insert(n.clone()) {
            eprintln!("[lyn] {}", n);
        }
    }
}

fn problem(text: &str, at: usize, message: String) -> Diagnostic {
    let at = loc_at(text, at);
    Diagnostic { file: "lyn.json".into(), line: at.line, col: at.col, severity: DiagnosticSeverity::Error, code: "lyn.json".into(), message, hint: None }
}

fn check(text: &str) -> Result<(), Diagnostic> {
    let json = Json::parse(text).map_err(|e| {
        let (at, what) = match e {
            JsonError::UnexpectedEof => (text.trim_end().len(), "it ends too early: a }, ] or \" is missing".to_string()),
            JsonError::UnexpectedChar(c @ ('}' | ']'), p) if text[..p].trim_end().ends_with(',') => (text[..p].trim_end().len() - 1, format!("there must be no comma before {}", c)),
            JsonError::UnexpectedChar('/', p) => (p, "JSON has no comments".into()),
            JsonError::UnexpectedChar(_, p) => (p, format!("{:?} can't stand here", text[p..].chars().next().unwrap_or(' '))),
            JsonError::TrailingCharacters(p) => (p, "there is more after its end".into()),
            JsonError::InvalidNumber(p) | JsonError::InvalidEscape(p) | JsonError::InvalidUnicode(p) => (p, e.to_string()),
            JsonError::MaxDepthExceeded => (0, e.to_string()),
        };
        problem(text, at, format!("this isn't valid JSON: {}", what))
    })?;
    let Some(pairs) = json.as_object() else { return Err(problem(text, 0, "it must be an object: { ... }".into())) };
    for (key, value) in pairs {
        // (where the key is; one with escapes in it is at the start)
        let quoted = Json::from(key.as_str()).to_json_string();
        let at = text.match_indices(&quoted).find(|(i, q)| text[i + q.len()..].trim_start().starts_with(':')).map_or(0, |(i, _)| i);
        let wants = match (key.as_str(), value) {
            (k, _) if k.starts_with('$') => continue,
            ("sources", Json::Object(o)) if !o.is_empty() && o.iter().all(|(_, v)| v.as_str().is_some()) => continue,
            ("sources", Json::Array(l)) if !l.is_empty() && l.iter().all(|v| v.as_str().is_some()) => continue,
            ("sources", _) => "folders, like {\"ui\": \"\"} or [\"ui\"]",
            ("pages", Json::Str(_) | Json::Bool(false)) => continue,
            ("pages", _) => "a folder in quotes, or false",
            ("navigation", Json::Str(s)) if matches!(s.to_ascii_lowercase().as_str(), "spa" | "mpa" | "ssr") => continue,
            ("navigation", _) => "\"spa\" or \"mpa\"",
            ("port", Json::Int(1..=65535)) => continue,
            ("port", _) => "a number from 1 to 65535",
            (k, v) if KEYS.contains(&k) => match v {
                Json::Str(_) => continue,
                _ => "a text in quotes",
            },
            _ => return Err(problem(text, at, format!("there is no setting {}: they are {}", quoted, KEYS[..KEYS.len() - 1].join(", ")))),
        };
        return Err(problem(text, at, format!("{} must be {}", quoted, wants)));
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn says_where_lyn_json_is_wrong() {
        for (text, line, col, says) in [
            ("{\n  \"bootstrap\": \"setup.rs\",\n}", 2, 26, "no comma before }"),
            ("{\n  \"bootstrap\": \"setup.rs\"\n  \"pages\": \"ui\"\n}", 3, 3, "'\"' can't stand here"),
            ("{\n  // mine\n}", 2, 3, "no comments"),
            ("{ \"public\": \"a\"", 1, 16, "ends too early"),
            ("{}\n{}", 2, 1, "more after its end"),
            ("[]", 1, 1, "must be an object"),
            ("{\n \"bootstap\": \"setup.rs\" }", 2, 2, "no setting \"bootstap\": they are name, sources"),
            ("{ \"bootstrap\": true }", 1, 3, "\"bootstrap\" must be a text in quotes"),
            ("{ \"navigation\": \"Turbo\" }", 1, 3, "must be \"spa\" or \"mpa\""),
            ("{ \"sources\": [\"ui\", 3] }", 1, 3, "must be folders"),
            ("{ \"port\": \"8080\" }", 1, 3, "must be a number from 1 to 65535"),
            ("", 1, 1, "ends too early"),
            ("{ \"port\": 80.5.1 }", 1, 15, "can't stand here"),
            ("{ \"port\": 1e }", 1, 11, "isn't valid JSON"),
            ("{ \"port\": 0 }", 1, 3, "from 1 to 65535"),
            ("{ \"name\": \"\\x\" }", 1, 14, "isn't valid JSON"),
            ("{ \"pages\": 3 }", 1, 3, "a folder in quotes, or false"),
            ("{\r\n  \"name\": null\r\n}", 2, 3, "\"name\" must be a text in quotes"),
            ("{ \"é</script>\": 1 }", 1, 3, "no setting \"é"),
            ("\u{feff}{}", 1, 1, "can't stand here"),
        ] {
            let d = check(text).expect_err(text);
            assert!((d.line, d.col) == (line, col) && d.message.contains(says), "{text}\n{d:?}");
        }
        check("{ \"$schema\": \"x\", \"sources\": {\"ui\": \"app\"}, \"pages\": false, \"navigation\": \"SSR\", \"bootstrap\": \"setup.rs\" }").unwrap();
        assert!(check(&"[".repeat(2000)).unwrap_err().message.contains("isn't valid JSON"), "nested too deep");
        // What can't be read as text isn't a project without settings
        let dir = std::env::temp_dir().join(format!("lyn_settings_{}", std::process::id()));
        let _ = fs::remove_dir_all(&dir);
        fs::create_dir_all(&dir).unwrap();
        assert!(load(&dir).is_ok(), "there is none");
        fs::write(dir.join("lyn.json"), [b'{', 0xff, b'}']).unwrap();
        assert!(load_or_say(&dir).unwrap_err().contains("isn't UTF-8"));
        fs::remove_file(dir.join("lyn.json")).unwrap();
        fs::create_dir(dir.join("lyn.json")).unwrap();
        assert!(load(&dir).is_err());
        fs::remove_dir_all(&dir).unwrap();
        check("{ \"name\": \"My app\", \"sources\": [\"ui\"], \"components\": \"ui/components\", \"navigation\": \"mpa\", \"database\": \"database/app.sqlite\", \"port\": 8080 }").unwrap();
    }
}
