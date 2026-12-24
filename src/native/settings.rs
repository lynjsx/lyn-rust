//! `lyn.json`, as every port of Lyn reads it: a wrong value is named, and its default used. An app doesn't start with a
//! file that can't be read, nor without its sources or its setup because of a typo.

use std::collections::BTreeSet;
use std::fs;
use std::path::{Component, Path};
use std::sync::Mutex;

use crate::compiler::diagnostics::loc_at;
use crate::compiler::{Diagnostic, DiagnosticSeverity};
use crate::compiler::project::LynConfig;
use crate::compiler::source_file;
use crate::config::Env;
use crate::json::{Json, JsonError};
use crate::sync::Held;

const KEYS: &[&str] = &["name", "sources", "pages", "components", "extension", "public", "cache", "navigation", "bootstrap", "database", "migrations", "port", "rpc_path"];
/// Without these an app would have no pages, or run without its sign-in and access rules: they stop it.
const NEEDED: &[&str] = &["sources", "bootstrap"];

/// The settings of the project in `dir` (the defaults when it has no lyn.json), or what it can't be run with. A wrong
/// value of another key is one of `problems`, and its default is used.
pub fn load(dir: &Path) -> Result<LynConfig, Diagnostic> {
    match read(dir) {
        (_, Some(d)) => Err(d),
        (config, None) => Ok(config),
    }
}

/// What can be read of lyn.json, with the defaults for the rest, and what an app must not start with.
pub(crate) fn read(dir: &Path) -> (LynConfig, Option<Diagnostic>) {
    let mut config = LynConfig::default();
    let stops = match fs::read(dir.join("lyn.json")).map(String::from_utf8) {
        // (some editors of Windows write a mark before the text)
        Ok(Ok(text)) => values(text.strip_prefix('\u{feff}').unwrap_or(&text), &mut config),
        Ok(Err(_)) => Some(problem("", 0, "it isn't UTF-8 text".into())),
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => None,
        Err(e) => Some(problem("", 0, e.to_string())),
    };
    config.look_for_old_database(dir);
    (config, stops)
}

/// The same as `load`, with the error as a line of text.
pub fn load_or_say(dir: &Path) -> Result<LynConfig, String> {
    load(dir).map_err(|d| super::run::show(&d))
}

/// The settings that a lyn.json with this text has.
pub(crate) fn of_text(text: &str) -> Result<LynConfig, String> {
    let mut config = LynConfig::default();
    values(text, &mut config).map_or(Ok(config), |d| Err(super::run::show(&d)))
}

/// Says once what is wrong in lyn.json without stopping the app, and what has another name by now (the old one works
/// too). What was put right and is wrong again is said again.
pub fn say_notices(config: &LynConfig, env: &Env) {
    static SAID: Mutex<BTreeSet<String>> = Mutex::new(BTreeSet::new());
    let old_key = env.get("APP_SECRET").is_some_and(|v| !v.is_empty()) && env.get("APP_KEY").is_none_or(|v| v.is_empty());
    let more = old_key.then(|| "APP_SECRET is now APP_KEY in .env (both work)".to_string());
    let wrong = config.problems.iter().map(|d| format!("{}:{}:{}: {} (the default is used)", d.file, d.line, d.col, d.message));
    let now: Vec<String> = wrong.chain(config.notices.iter().cloned()).chain(more).chain(env.notice()).collect();
    let mut said = SAID.lock().held();
    for n in new_lines(&mut said, now) {
        eprintln!("[lyn] {}", n);
    }
}

/// Those of `now` that aren't in `said`, which has the ones of `now` afterwards.
fn new_lines(said: &mut BTreeSet<String>, now: Vec<String>) -> Vec<String> {
    said.retain(|s| now.contains(s));
    now.into_iter().filter(|n| said.insert(n.clone())).collect()
}

fn problem(text: &str, at: usize, message: String) -> Diagnostic {
    let at = loc_at(text, at);
    Diagnostic { file: "lyn.json".into(), line: at.line, col: at.col, severity: DiagnosticSeverity::Error, code: "lyn.json".into(), message, hint: None }
}

/// Puts what `text` says into `config`: a wrong value is one of its problems. What an app can't be run with is returned.
fn values(text: &str, config: &mut LynConfig) -> Option<Diagnostic> {
    let json = match Json::parse(text) {
        Ok(j) => j,
        Err(e) => {
            let (at, what) = match e {
                JsonError::UnexpectedEof => (text.trim_end().len(), "it ends too early: a }, ] or \" is missing".to_string()),
                JsonError::UnexpectedChar(c @ ('}' | ']'), p) if text[..p].trim_end().ends_with(',') => (text[..p].trim_end().len() - 1, format!("there must be no comma before {}", c)),
                JsonError::UnexpectedChar('/', p) => (p, "JSON has no comments".into()),
                JsonError::UnexpectedChar(_, p) => (p, format!("{:?} can't stand here", text[p..].chars().next().unwrap_or(' '))),
                JsonError::TrailingCharacters(p) => (p, "there is more after its end".into()),
                JsonError::InvalidNumber(p) | JsonError::InvalidEscape(p) | JsonError::InvalidUnicode(p) => (p, e.to_string()),
                JsonError::MaxDepthExceeded => (0, e.to_string()),
            };
            return Some(problem(text, at, format!("this isn't valid JSON: {}", what)));
        }
    };
    let Some(pairs) = json.as_object() else { return Some(problem(text, 0, "it must be an object: { ... }".into())) };
    let mut stops = None;
    for (key, value) in pairs {
        let known = KEYS.contains(&key.as_str());
        if key.starts_with('$') || known && matches!(value, Json::Null) {
            continue; // ("$schema", and a key that is as good as left out)
        }
        // (where the key is; one with escapes in it is at the start)
        let quoted = Json::from(key.as_str()).to_json_string();
        let at = text.match_indices(&quoted).find(|(i, q)| text[i + q.len()..].trim_start().starts_with(':')).map_or(0, |(i, _)| i);
        if !known {
            match NEEDED.iter().find(|k| json.get(k).is_none() && alike(k, key)) {
                Some(k) => stops = stops.or(Some(problem(text, at, format!("there is no setting {}: is it \"{}\"?", quoted, k)))),
                None => config.notices.push(format!("lyn.json: there is no setting {}, so it is ignored", quoted)),
            }
        } else if let Err(wants) = set(config, key, value) {
            let wrong = problem(text, at, format!("{} must be {}", quoted, wants));
            // (nor does an app go on with an empty database in place of the one it names)
            if NEEDED.contains(&key.as_str()) || key == "database" && value.as_str().is_some_and(|v| !v.trim().is_empty()) {
                stops = stops.or(Some(wrong));
            } else {
                config.problems.push(wrong);
            }
        }
    }
    stops
}

/// Gives the setting `key` its value, or says what it has to be.
fn set(config: &mut LynConfig, key: &str, value: &Json) -> Result<(), &'static str> {
    let text = |wants: &'static str| match value.as_str() {
        Some(v) if !v.trim().is_empty() && !v.contains('\0') => Ok(v.to_string()),
        _ => Err(wants),
    };
    const FOLDER: &str = "a folder in quotes";
    match key {
        "name" => config.name = Some(text("the app's name in quotes")?.trim().to_string()),
        "sources" => config.sources = sources(value).ok_or("folders, like {\"ui\": \"\"} or [\"ui\"]")?,
        "pages" => config.pages = if let Json::Bool(false) = value { None } else { Some(text("a folder in quotes, or false")?) },
        "components" => config.components = text(FOLDER)?,
        "extension" => config.extension = value.as_str().and_then(source_file::extension).ok_or("\"lynrs\" or \"lrs\"")?,
        "public" => config.public = text(FOLDER)?,
        "migrations" => config.migrations = text(FOLDER)?,
        "cache" => {
            let wants = "a folder of its own in quotes";
            let folder = text(wants)?;
            // (the app is written there: it can't be the project itself)
            if !Path::new(&folder).components().any(|c| matches!(c, Component::Normal(_))) {
                config.cache_given = Some(folder);
                return Err(wants);
            }
            config.cache = folder;
        }
        "navigation" => {
            let wants = "\"spa\" or \"mpa\"";
            match text(wants)?.to_ascii_lowercase().as_str() {
                "spa" => config.navigation = "spa".into(),
                "mpa" => config.navigation = "mpa".into(),
                "ssr" => {
                    config.navigation = "mpa".into();
                    config.notices.push("lyn.json: \"navigation\": \"ssr\" is now \"mpa\" (both work)".into());
                }
                _ => return Err(wants),
            }
        }
        "bootstrap" => config.bootstrap = Some(text("a Rust file in quotes")?),
        "database" => {
            let wants = "a SQLite file in quotes: Lyn Rust has no other databases";
            config.database = Some(LynConfig::sqlite_file(&text("a SQLite file in quotes")?).map_err(|_| wants)?);
        }
        "port" => {
            let number = value.as_i64().and_then(|p| u16::try_from(p).ok()).or_else(|| value.as_str()?.parse().ok());
            config.port = Some(number.filter(|p| *p > 0).ok_or("a number from 1 to 65535")?);
        }
        _ => {
            let wants = "a path in quotes that begins with /";
            config.rpc_path = Some(text(wants)?).filter(|p| p.starts_with('/')).ok_or(wants)?;
        }
    }
    Ok(())
}

/// The source folders: an object (what each folder maps to isn't used), or a list of the folders alone.
fn sources(value: &Json) -> Option<std::collections::BTreeMap<String, String>> {
    let folders: Vec<(&str, &str)> = match value {
        Json::Object(o) => o.iter().map(|(k, v)| if let Json::Null = v { Some((k.as_str(), "")) } else { Some((k.as_str(), v.as_str()?)) }).collect::<Option<_>>()?,
        Json::Array(l) => l.iter().map(|v| Some((v.as_str()?, ""))).collect::<Option<_>>()?,
        _ => return None,
    };
    (!folders.is_empty() && folders.iter().all(|(f, _)| !f.is_empty())).then(|| folders.iter().map(|(f, to)| (f.to_string(), to.to_string())).collect())
}

/// Whether `b` is likely `a` with a typo in it: at most two letters are different, missing or too many.
fn alike(a: &str, b: &str) -> bool {
    distance(a, b) <= 2
}

/// How many letters are different, missing or too many.
pub(crate) fn distance(a: &str, b: &str) -> usize {
    let b: Vec<char> = b.to_lowercase().chars().take(a.len() + 3).collect();
    let mut row: Vec<usize> = (0..=b.len()).collect();
    for (i, x) in a.chars().enumerate() {
        let mut before = std::mem::replace(&mut row[0], i + 1);
        for (j, y) in b.iter().enumerate() {
            let here = (before + usize::from(x != *y)).min(row[j] + 1).min(row[j + 1] + 1);
            before = std::mem::replace(&mut row[j + 1], here);
        }
    }
    row[b.len()]
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_database_is_a_file() {
        for (named, file) in [
            ("data/shop.sqlite", "data/shop.sqlite"), ("sqlite:data/shop.sqlite", "data/shop.sqlite"), ("SQLite://data/shop.sqlite", "data/shop.sqlite"),
            ("sqlite:///srv/shop.sqlite", "/srv/shop.sqlite"), ("file:shop.db", "shop.db"), ("file:///srv/shop.db", "/srv/shop.db"), ("sqlite::memory:", ":memory:"),
            ("C:\\data\\shop.db", "C:\\data\\shop.db"), ("./a:b.db", "./a:b.db"), ("a:b.db", "a:b.db"), ("ab:c.db", "ab:c.db"),
        ] {
            assert_eq!(LynConfig::sqlite_file(named).as_deref(), Ok(file), "{named}");
            assert_eq!(of_text(&format!("{{\"database\": {}}}", Json::from(named).to_json_string())).unwrap().database.as_deref(), Some(file));
        }
        for named in ["postgres://app:S3cr/et@1@db.test/shop", "mysql:host=db.test;password=S3cr/et@1", "libsql://S3cr/et@1", "sqlite:", "file://", "sqlite:shop.db?mode=ro"] {
            let why = LynConfig::sqlite_file(named).unwrap_err();
            assert!(!why.contains("S3cr"), "{why}");
            let why = of_text(&format!("{{\"name\": \"Shop\",\n\"database\": \"{named}\"}}")).unwrap_err();
            assert!(why.contains("lyn.json:2:") && why.contains("a SQLite file") && !why.contains("S3cr"), "{why}");
        }
    }

    #[test]
    fn says_where_lyn_json_is_wrong() {
        for (text, line, col, says) in [
            ("{\n  \"bootstrap\": \"setup.rs\",\n}", 2, 26, "no comma before }"),
            ("{\n  \"bootstrap\": \"setup.rs\"\n  \"pages\": \"ui\"\n}", 3, 3, "'\"' can't stand here"),
            ("{\n  // mine\n}", 2, 3, "no comments"),
            ("{ \"public\": \"a\"", 1, 16, "ends too early"),
            ("{}\n{}", 2, 1, "more after its end"),
            ("[]", 1, 1, "must be an object"),
            ("", 1, 1, "ends too early"),
            ("{ \"port\": 80.5.1 }", 1, 15, "can't stand here"),
            ("{ \"port\": 1e }", 1, 11, "isn't valid JSON"),
            ("{ \"name\": \"\\x\" }", 1, 14, "isn't valid JSON"),
            // What an app must not run without
            ("{ \"bootstrap\": true }", 1, 3, "\"bootstrap\" must be a Rust file in quotes"),
            ("{ \"bootstrap\": \"\" }", 1, 3, "\"bootstrap\" must be a Rust file in quotes"),
            ("{ \"port\": 0,\n \"sources\": [\"ui\", 3] }", 2, 2, "must be folders"),
            ("{ \"sources\": {} }", 1, 3, "must be folders"),
            ("{ \"sources\": {\"ui\": 1} }", 1, 3, "must be folders"),
            ("{ \"sources\": [\"\"] }", 1, 3, "must be folders"),
            ("{ \"sources\": \"ui\" }", 1, 3, "must be folders"),
            ("{\n \"bootstap\": \"setup.rs\" }", 2, 2, "no setting \"bootstap\": is it \"bootstrap\"?"),
            ("{ \"BootStrap\": \"setup.rs\" }", 1, 3, "is it \"bootstrap\"?"),
            ("{ \"source\": [\"ui\"] }", 1, 3, "is it \"sources\"?"),
        ] {
            let d = values(text, &mut LynConfig::default()).expect(text);
            assert!((d.line, d.col) == (line, col) && d.message.contains(says), "{text}\n{d:?}");
        }
        assert!(values(&"[".repeat(2000), &mut LynConfig::default()).unwrap().message.contains("isn't valid JSON"), "nested too deep");
        // What can't be read as text isn't a project without settings
        let dir = crate::temp::Temp::new("lyn_settings");
        assert!(load(&dir).is_ok(), "there is none");
        fs::write(dir.join("lyn.json"), [b'{', 0xff, b'}']).unwrap();
        assert!(load_or_say(&dir).unwrap_err().contains("isn't UTF-8"));
        fs::write(dir.join("lyn.json"), "\u{feff}{\"port\": 81}\r\n").unwrap();
        assert_eq!(load(&dir).unwrap().port, Some(81), "of a Windows editor");
        fs::remove_file(dir.join("lyn.json")).unwrap();
        fs::create_dir(dir.join("lyn.json")).unwrap();
        assert!(load(&dir).is_err());
    }

    /// One wrong value is named, with its place. The others count, and its default stands in for it.
    #[test]
    fn a_wrong_value_doesnt_lose_the_others() {
        let mut all = LynConfig::default();
        let text = "{ \"$schema\": \"x\", \"name\": \" My app \", \"sources\": {\"ui\": \"app\", \"more\": null}, \"pages\": false, \"components\": \"c\", \"extension\": \"lrs\", \"public\": \"p\", \"cache\": \"data/cache\", \"navigation\": \"MPA\", \"bootstrap\": \"setup.rs\", \"database\": \"d\", \"migrations\": \"m\", \"port\": \"8081\", \"rpc_path\": \"/calls\" }";
        assert!(values(text, &mut all).is_none() && all.problems.is_empty() && all.notices.is_empty(), "{:?} {:?}", all.problems, all.notices);
        let shown = |c: &LynConfig| format!("{:?} {:?} {:?} {} {} {} {} {} {:?} {:?} {} {:?} {}", c.name, c.sources, c.pages, c.components, c.extension, c.public, c.cache, c.navigation, c.bootstrap, c.database, c.migrations, c.port, c.rpc_path);
        assert_eq!(shown(&all), r#"Some("My app") {"more": "", "ui": "app"} None c lrs p data/cache mpa Some("setup.rs") Some("d") m Some(8081) /calls"#);
        // Left out, or as good as that
        let mut none = LynConfig::default();
        let nulls = format!("{{{}}}", KEYS.iter().map(|k| format!("\"{k}\": null")).collect::<Vec<_>>().join(","));
        assert!(values(&nulls, &mut none).is_none() && none.problems.is_empty());
        let defaults = shown(&LynConfig::default());
        assert_eq!(shown(&none), defaults);
        for (key, wants, wrong) in [
            ("name", "the app's name", &["3", "\"\"", "\"  \"", "[]", "\"a\\u0000b\""][..]),
            ("pages", "a folder in quotes, or false", &["true", "3", "\"\"", "{}"]),
            ("components", "a folder in quotes", &["false", "\"\"", "1e400"]),
            ("extension", "\"lynrs\" or \"lrs\"", &["\"rs\"", "\".lrs\"", "\"LRS\"", "7", "[\"lynrs\"]", "\"\"", "\"../lrs\"", "\" lrs\""]),
            ("public", "a folder in quotes", &["false", "\"\"", "\"a\\u0000\""]),
            ("migrations", "a folder in quotes", &["[\"m\"]", "\"\""]),
            ("cache", "a folder of its own", &["\"\"", "\".\"", "\"./\"", "\"..\"", "\"/\"", "7"]),
            ("navigation", "\"spa\" or \"mpa\"", &["\"Turbo\"", "true", "\"\""]),
            ("database", "a SQLite file", &["\"\"", "{}"]),
            ("port", "a number from 1 to 65535", &["0", "-1", "65536", "80.5", "\"\"", "\"80x\"", "true", "99999999999999999999", "\"70000\""]),
            ("rpc_path", "begins with /", &["\"calls\"", "3", "\"\""]),
        ] {
            for w in wrong {
                // (another key before it, and one after it)
                let mut c = LynConfig::default();
                assert!(values(&format!("{{\"bootstrap\": \"setup.rs\",\r\n  \"{key}\": {w},\n\"sources\": [\"src\"]}}"), &mut c).is_none(), "{key} {w}");
                assert!(c.problems.len() == 1 && (c.problems[0].line, c.problems[0].col) == (2, 3) && c.problems[0].message.starts_with(&format!("\"{key}\" must be ")) && c.problems[0].message.contains(wants), "{key} {w}: {:?}", c.problems);
                assert!(c.bootstrap.as_deref() == Some("setup.rs") && c.sources.contains_key("src"), "{key} {w}");
                (c.bootstrap, c.sources) = (None, LynConfig::default().sources);
                assert_eq!(shown(&c), defaults, "{key} {w}");
            }
        }
        // Two wrong ones are both named; what isn't a setting is ignored, and said
        let mut c = LynConfig::default();
        assert!(values("{\"port\": \"x\", \"name\": 1, \"page\": \"web\", \"é</script>\": 1, \"public\": \"web\"}", &mut c).is_none());
        assert_eq!((c.problems.len(), c.notices.len(), c.public.as_str(), c.pages.as_deref()), (2, 2, "web", Some("ui/pages")));
        assert!(c.notices[0].contains("no setting \"page\", so it is ignored"), "{:?}", c.notices);
        // Something that looks like a needed setting, when that one is there too
        assert!(values("{\"bootstrap\": \"setup.rs\", \"bootstrap2\": \"x\"}", &mut LynConfig::default()).is_none());
        for (a, b, yes) in [("bootstrap", "boot", false), ("bootstrap", "boostrap", true), ("sources", "resources", true), ("sources", "", false), ("sources", "éééééééééééééééé", false), ("bootstrap", "bootstrapping", false)] {
            assert_eq!(alike(a, b), yes, "{a} {b}");
        }
    }

    #[test]
    fn lines_are_said_once() {
        let mut said = BTreeSet::new();
        let mut now = |l: &[&str]| new_lines(&mut said, l.iter().map(|s| s.to_string()).collect()).len();
        assert_eq!([now(&["a", "b", "a"]), now(&["b", "a"]), now(&["b"]), now(&["a", "b"]), now(&[])], [2, 0, 0, 1, 0], "one that was put right and is wrong again is said again");
    }
}
