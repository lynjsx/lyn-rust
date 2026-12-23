//! The one place that takes secrets out of the messages of errors before Studio shows or keeps them, and out of those of
//! the Admin Console: a driver's message can repeat the address it was given, password included.

use std::borrow::Cow;
use std::path::Path;
use std::sync::RwLock;

use super::redact::MASK;
use crate::config::{is_secret_key, Env};
use crate::sync::Held;

const CHARACTERS: usize = 1000;
/// More of a message than this isn't even looked at.
const BYTES: usize = 64 * 1024;
/// What a shell sets to a path, not to a secret, whatever the name looks like.
const PATHS: [&str; 3] = ["PWD", "OLDPWD", "SSH_AUTH_SOCK"];

/// The values of the settings that are secret, the longest first: one may be a part of another.
static KNOWN: RwLock<Vec<String>> = RwLock::new(Vec::new());

/// Has the values of an app's secret settings taken out from now on: those of its `.env` and of the environment.
pub(crate) fn know(env: &Env) {
    let process = std::env::vars_os().filter_map(|(k, v)| Some((k.into_string().ok()?, v.into_string().ok()?)));
    let mut known = KNOWN.write().held();
    for (key, value) in env.iter().map(|(k, v)| (k.clone(), v.clone())).chain(process) {
        // (a shorter one is in every text)
        if value.len() < 4 || !is_secret_key(&key) || PATHS.contains(&key.as_str()) || is_folder(&value) {
            continue;
        }
        for form in [crate::native::rt::url_encode(&value), value] {
            if !known.contains(&form) {
                known.push(form);
            }
        }
    }
    known.sort_by_key(|k| std::cmp::Reverse(k.len()));
}

/// A setting that is a folder isn't a secret: the app's own is in the message of each error in its files.
fn is_folder(value: &str) -> bool {
    let path = Path::new(value);
    path.is_absolute() && path.is_dir()
}

/// What `secrets` leaves of a message, at most 1,000 characters of it.
pub(crate) fn message(text: &str) -> String {
    cut(&secrets(&start(text, BYTES).0), CHARACTERS).into_owned()
}

/// The same with all of it that is looked at, for the terminal.
pub(crate) fn whole(text: &str) -> String {
    secrets(&start(text, BYTES).0)
}

/// `text` without the user and password of an address (also one that can't be parsed, or without a scheme), the values of
/// `password=` and the like, and those of secret settings.
pub(crate) fn secrets(text: &str) -> String {
    let text = settings(text);
    let mut out = String::with_capacity(text.len());
    // (an address ends at the first white space)
    for part in text.split_inclusive(|c: char| c.is_ascii_whitespace() || c == '\u{b}') {
        let word = part.trim_end_matches(|c: char| c.is_ascii_whitespace() || c == '\u{b}');
        out.push_str(&address(word));
        out.push_str(&part[word.len()..]);
    }
    passwords(&out)
}

fn settings(text: &str) -> Cow<'_, str> {
    let known = KNOWN.read().held();
    if !known.iter().any(|k| text.contains(k.as_str())) {
        return text.into();
    }
    let mut out = String::with_capacity(text.len());
    let mut rest = text;
    while let Some(c) = rest.chars().next() {
        if let Some(k) = known.iter().find(|k| rest.starts_with(k.as_str())) {
            out.push_str(MASK);
            rest = &rest[k.len()..];
        } else {
            out.push(c);
            rest = &rest[c.len_utf8()..];
        }
    }
    out.into()
}

/// A word without what an address in it has before its last @ (`S3cr/et@1` is a password somebody has):
/// `redis://app:secret@host`, and `app:secret@host` as many clients are given it. `ann@x.example` has no password and stays.
fn address(word: &str) -> Cow<'_, str> {
    let Some(at) = word.rfind('@') else { return word.into() };
    let before = &word[..at];
    if let Some(scheme) = before.find("://") {
        return format!("{}{}{}", &before[..scheme + 3], MASK, &word[at..]).into();
    }
    // The first colon with something behind it; not one after a closing quote, as in {"id":7,"to":"ann@x.example"}
    let Some(colon) = before.match_indices(':').map(|c| c.0).find(|c| c + 1 < at && !quote_ends(&before[..*c])) else { return word.into() };
    let user = before[..colon].rfind(['"', '\'', '`', '(', '<', '[', '{', '=', ',', ';']).map_or(0, |i| i + 1);
    format!("{}{}{}", &before[..user], MASK, &word[at..]).into()
}

/// Whether `text` ends with a quote that closes: one at the start, or after a sign (`dsn=':secret@host'`), opens.
fn quote_ends(text: &str) -> bool {
    let name = text.trim_end_matches(['"', '\'', '\\']); // (also \", in JSON that is a text of other JSON)
    text.ends_with(['"', '\'']) && name.chars().next_back().is_some_and(|c| !"(<[{=,;:`".contains(c))
}

/// Takes out what stands after `password=`, `passwd=` and `pwd=`.
fn passwords(text: &str) -> String {
    let mut out = String::with_capacity(text.len());
    let mut from = 0;
    for (equals, _) in text.match_indices('=') {
        let name = text[..equals].trim_end().as_bytes();
        let is_one = ["password", "passwd", "pwd"].iter().any(|n| name.len() >= n.len() && name[name.len() - n.len()..].eq_ignore_ascii_case(n.as_bytes()));
        if equals < from || !is_one {
            continue;
        }
        let rest = &text[equals + 1..];
        let value = rest.trim_start();
        let start = equals + 1 + rest.len() - value.len();
        let long = match value.chars().next() {
            Some(q @ ('"' | '\'')) => value[1..].find(q).map_or(value.len(), |i| i + 2),
            _ => value.find(|c: char| c.is_whitespace() || ";,&)".contains(c)).unwrap_or(value.len()),
        };
        if long > 0 {
            out.push_str(&text[from..start]);
            out.push_str(MASK);
            from = start + long;
        }
    }
    out.push_str(&text[from..]);
    out
}

/// At most `characters` of a text, then … when there was more.
pub(crate) fn cut(text: &str, characters: usize) -> Cow<'_, str> {
    if text.len() <= characters {
        return text.into();
    }
    text.char_indices().nth(characters).map_or(text.into(), |(at, _)| format!("{}…", &text[..at]).into())
}

/// The start of a text of any size: at most `bytes` of it, then … when there was more; and whether there was.
pub(crate) fn start(text: &str, bytes: usize) -> (Cow<'_, str>, bool) {
    if text.len() <= bytes {
        return (text.into(), false);
    }
    let mut end = bytes;
    while !text.is_char_boundary(end) {
        end -= 1;
    }
    (format!("{}…", &text[..end]).into(), true)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn addresses_and_passwords() {
        for (text, shown) in [
            ("redis://app:S3cr/et@1@cache.test:6379/2 is down", "redis://••••••••@cache.test:6379/2 is down"),
            ("no answer from app:S3cr/et@1@host", "no answer from ••••••••@host"),
            ("(app:S3cr/et@1@host)", "(••••••••@host)"), ("dsn=app:S3cr/et@1@host", "dsn=••••••••@host"), ("dsn=':S3cr/et@1@host'", "dsn='••••••••@host'"), (":S3cr/et@1@host", "••••••••@host"),
            (r#"{"url":"app:s3cret@host"}"#, r#"{"url":"••••••••@host"}"#), (r#"{"url":"redis://app:s3cret@host"}"#, r#"{"url":"redis://••••••••@host"}"#),
            // (parsed as nothing by any client)
            ("smtp://a b://x:y@z q://@", "smtp://a b://••••••••@z q://••••••••@"),
            ("password=S3cr/et@1; b=2", "password=••••••••; b=2"), ("PWD = 'S3cr et' x", "PWD = •••••••• x"), ("passwd=\"S3cr et", "passwd=••••••••"), ("db_password=S3cret&x=1", "db_password=••••••••&x=1"),
            ("password=a password=b", "password=•••••••• password=••••••••"),
            // What isn't one stays
            ("ann@x.example", "ann@x.example"), (r#"{"to":"ann@x.example"}"#, r#"{"to":"ann@x.example"}"#), (r#"{"id":7,"to":"ann@x.example"}"#, r#"{"id":7,"to":"ann@x.example"}"#),
            (r#""{\"id\":7,\"to\":\"ann@x.example\"}""#, r#""{\"id\":7,\"to\":\"ann@x.example\"}""#), ("to:@x", "to:@x"), ("at 12:30 @noon", "at 12:30 @noon"), ("password=", "password="), ("a = b, é🫖\t\n x", "a = b, é🫖\t\n x"), ("", ""),
        ] {
            assert_eq!(secrets(text), shown, "{text}");
            assert!(!message(text).contains("S3cr") && !message(text).contains("et@1"), "{text}");
        }
        for s in ["app:S3cr/et@1@host é", "password='é x' 🫖=1", "\"a\":'b:c@d\""] {
            (0..=s.len()).filter(|i| s.is_char_boundary(*i)).for_each(|i| drop(secrets(&s[i..])));
        }
    }

    #[test]
    fn secret_settings() {
        let mut env = Env::new();
        let dir = std::env::temp_dir();
        for (k, v) in [("MASK_TEST_TOKEN", "mask-test/value 1"), ("MASK_TEST_KEY", "mask-test/value 1 and more"), ("MASK_SHORT_KEY", "abc"), ("MASK_NAME", "mask-test-name"), ("PWD", "/mask-test-pwd"), ("OLDPWD", "/mask-test-pwd"), ("SSH_AUTH_SOCK", "/mask-test-sock"), ("MASK_KEY_FOLDER", &dir.to_string_lossy())] {
            env.set(k, v);
        }
        know(&env);
        know(&env);
        assert_eq!(message("a mask-test/value 1 and more, mask-test/value 1; mask-test%2Fvalue%201."), format!("a {MASK}, {MASK}; {MASK}."));
        let same = format!("abc mask-test-name /mask-test-pwd /mask-test-sock {}", dir.display());
        assert_eq!(message(&same), same);
    }

    #[test]
    fn long_ones_are_cut_between_characters() {
        assert_eq!((cut("é🫖a", 3), cut("é🫖ab", 3), cut("", 0)), ("é🫖a".into(), "é🫖a…".into(), "".into()));
        assert_eq!((start("é🫖", 6), start("é🫖", 5), start("é🫖", 1)), (("é🫖".into(), false), ("é…".into(), true), ("…".into(), true)));
        assert_eq!(message(&"é".repeat(5000)), format!("{}…", "é".repeat(1000)));
        // The secret begins before the cut, and is taken out before it
        let long = format!("{} app:S3cr/et@1@host", "x".repeat(985));
        assert_eq!(message(&long), format!("{} {MASK}@host", "x".repeat(985)));
        let start = std::time::Instant::now();
        message(&"a:b@c=".repeat(4_000_000));
        assert!(start.elapsed().as_secs() < 5);
    }
}
