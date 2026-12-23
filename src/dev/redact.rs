//! Takes secrets out of what the profiler keeps: values under names such as `password` or `token`, in JSON that can be read
//! and in text that can't be (JSON that is cut off, a form, an address, the fields of a page), password hashes and signed
//! tokens anywhere, and wherever else a value is repeated that was taken out once.

use std::collections::BTreeSet;

use crate::http::security::percent_decode;
use crate::json::Json;

pub(crate) const MASK: &str = "••••••••";
const KEYS: [&str; 13] = ["password", "passwd", "pwd", "passphrase", "secret", "token", "apikey", "privatekey", "credential", "authorization", "creditcard", "cardnumber", "cvv"];

/// Whether a name is one of a secret: `apiKey`, `api_key` and `X-Api-Key` are the same.
pub(crate) fn is_secret(name: &str) -> bool {
    let plain: String = name.chars().filter(char::is_ascii_alphanumeric).map(|c| c.to_ascii_lowercase()).collect();
    // (a word of its own: `className` has these letters too)
    let ssn = name.match_indices(['s', 'S']).any(|(i, _)| {
        let rest = &name.as_bytes()[i..];
        rest.len() >= 3 && rest[..3].eq_ignore_ascii_case(b"ssn") && !name[..i].ends_with(|c: char| c.is_ascii_alphabetic()) && !rest.get(3).is_some_and(u8::is_ascii_lowercase)
    });
    ssn || KEYS.iter().any(|k| plain.contains(k))
}

/// A password's hash.
fn is_hash(v: &str) -> bool {
    ["$2a$", "$2b$", "$2x$", "$2y$", "$argon2", "$pbkdf2"].iter().any(|h| v.starts_with(h))
}

/// The values that one request had under secret names.
#[derive(Default)]
pub(crate) struct Secrets(BTreeSet<String>);

impl Secrets {
    pub fn remember(&mut self, v: &Json) {
        let text = v.to_string_value();
        let kept = match v {
            Json::Str(s) => !s.is_empty() && s != MASK,
            Json::Int(_) | Json::Float(_) => text.len() >= 4,
            _ => false,
        };
        if kept {
            self.0.insert(text);
        }
    }

    /// Remembers what is under secret names in `v`, at any depth.
    pub fn collect(&mut self, v: &Json, key: &str) {
        match v {
            Json::Object(o) => o.iter().for_each(|(k, v)| self.collect(v, if is_secret(key) { key } else { k })),
            Json::Array(a) => a.iter().for_each(|v| self.collect(v, key)),
            v if is_secret(key) => self.remember(v),
            _ => {}
        }
    }

    /// Whether this is one of the values, or a password's hash.
    pub fn has(&self, v: &Json) -> bool {
        let text = if matches!(v, Json::Array(_) | Json::Object(_)) { String::new() } else { v.to_string_value() };
        // (what a statement was given is kept without its end when it is long)
        let start = text.strip_suffix('…').filter(|t| t.len() >= 1000);
        is_hash(&text) || self.0.contains(&text) || start.is_some_and(|t| self.0.iter().any(|s| s.starts_with(t)))
    }

    /// `text` without the values, as they are or as an address, JSON or HTML has them. (Not those so short that they are in
    /// every text.)
    pub fn forget(&self, text: &str) -> String {
        let mut forms: Vec<String> = Vec::new();
        for s in self.0.iter().filter(|s| s.len() >= 4) {
            let json = Json::from(s.as_str()).to_json_string();
            let encoded = crate::native::rt::url_encode(s);
            forms.extend([s.clone(), encoded.replace("%20", "+"), encoded, json[1..json.len() - 1].into(), crate::core::escape_html(s)]);
        }
        // (the longest first: one may be a part of another)
        forms.sort_by_key(|f| std::cmp::Reverse(f.len()));
        forms.dedup();
        let mut out = text.to_string();
        for f in forms.iter().filter(|f| text.contains(f.as_str())) {
            out = out.replace(f.as_str(), MASK);
        }
        out
    }

    /// `text`, which nothing could read, without the values and without what stands after a secret name.
    pub fn redact(&self, text: &str) -> String {
        super::mask::secrets(&redact(&self.forget(text)))
    }
}

/// How long a text is at whose start a value stands that ends before one of `ends`, or at its closing quote.
fn value_length(rest: &str, ends: &[char]) -> usize {
    let mut escaped = false;
    match rest.chars().next() {
        Some(q @ ('"' | '\'')) => rest[1..].char_indices().find(|(_, c)| {
            let end = *c == q && !escaped;
            escaped = *c == '\\' && !escaped;
            end
        }).map_or(rest.len(), |(i, _)| i + 2),
        _ => rest.find(|c: char| ends.contains(&c) || c.is_whitespace()).unwrap_or(rest.len()),
    }
}

/// The name that ends `before`: in quotes (`"api key"`), or a word up to one of `stops`.
fn name_before<'a>(before: &'a str, stops: &[char]) -> &'a str {
    if let Some(inside) = before.strip_suffix(['"', '\'']) {
        return inside.rfind(['"', '\'']).map_or(inside, |i| &inside[i + 1..]);
    }
    let start = before.rfind(|c: char| stops.contains(&c) || c.is_whitespace());
    start.map_or(before, |i| &before[i + before[i..].chars().next().map_or(1, char::len_utf8)..])
}

fn redact(text: &str) -> String {
    let mut out = String::with_capacity(text.len());
    let mut kept = 0; // (up to here it is in `out`)
    let mut at = 0;
    let bytes = text.as_bytes();
    while at < bytes.len() {
        let (before, rest) = (&text[..at], &text[at..]);
        // What to take out from here: (where it begins, how long it is)
        let hidden: Option<(usize, usize)> = match bytes[at] {
            b':' if rest.starts_with("://") => {
                // https://name:password@host
                let host = &rest[3..3 + rest[3..].find(['/', '?', '#', ' ', '\n', '"', '\'']).unwrap_or(rest.len() - 3)];
                let end = host.rfind('@').unwrap_or(host.len());
                let value = host[..end].find(':').map(|c| (c + 1, &host[c + 1..end]));
                // (without the @, which may be cut off: a port is digits, and [::1] is an address)
                let is_one = |v: &str| end < host.len() || !(host.starts_with('[') || v.bytes().all(|b| b.is_ascii_digit()));
                value.filter(|(_, v)| is_one(v)).map(|(c, v)| (at + 3 + c, v.len()))
            }
            b':' => {
                let name = name_before(before.trim_end(), &[',', '{', '}', '[', ']', '(', ')', ';', '=', '<', '>']);
                let skip = rest.len() - rest[1..].trim_start().len();
                let value = &rest[skip..];
                if value.starts_with(['{', '[']) && (name == "args" || is_secret(name)) {
                    // Where it ends isn't known, and arguments go by position: all that follows goes
                    Some((at + skip, value.len()))
                } else {
                    // ("Bearer x" is one value)
                    let scheme = ["bearer ", "basic "].iter().find(|s| value.get(..s.len()).is_some_and(|v| v.eq_ignore_ascii_case(s))).map_or(0, |s| s.len());
                    is_secret(name).then(|| (at + skip, scheme + value_length(&value[scheme..], &[',', '}', ']', '{', '[', ';'])))
                }
            }
            b'=' => {
                let name = name_before(before, &['=', '&', '?', ';', '<', '>', ',', '(', '{', '#']);
                let name = percent_decode(name).unwrap_or_else(|| name.into());
                if ["name", "id"].contains(&name.as_str()) { of_field(text, at) } else {
                    is_secret(&name).then(|| (at + 1, value_length(&rest[1..], &['&', ';', '<', '>'])))
                }
            }
            b'$' if is_hash(rest) => Some((at, value_length(rest, &['"', '\'', '<', '>', '&', ',']))),
            b'e' if rest.starts_with("eyJ") && !before.ends_with(|c: char| c.is_alphanumeric() || c == '_') => {
                let long = rest.find(|c: char| !(c.is_ascii_alphanumeric() || "-_.".contains(c))).unwrap_or(rest.len());
                (rest[..long].matches('.').count() >= 2).then_some((at, long))
            }
            _ => None,
        };
        match hidden.filter(|(start, long)| *long > 0 && *start >= kept) {
            Some((start, long)) => {
                out.push_str(&text[kept..start]);
                // (what is masked already stays as it is)
                let quoted = text[start..].starts_with(['"', '\'']) && long > 1;
                let (open, close) = if quoted { (&text[start..=start], text[start + 1..start + long].ends_with(&text[start..=start])) } else { ("", false) };
                out.push_str(open);
                out.push_str(MASK);
                out.push_str(if close { open } else { "" });
                kept = start + long;
                at = kept;
            }
            None => at += text[at..].chars().next().map_or(1, char::len_utf8),
        }
    }
    out.push_str(&text[kept..]);
    out
}

/// The value of a field with a secret name, whose `name=` ends at `at`: of a page (`<input name="token" value="...">`), or of a
/// form with files, where it stands after an empty line and before the next `--`.
fn of_field(text: &str, at: usize) -> Option<(usize, usize)> {
    let value = &text[at + 1..];
    let long = value_length(value, &['>', ';']);
    if !is_secret(value[..long].trim_matches(['"', '\''])) {
        return None;
    }
    let after = at + 1 + long;
    let tag_end = text[after..].find('>').map_or(text.len(), |i| after + i);
    if text[..at].rfind('<').is_some_and(|open| !text[open..at].contains('>')) {
        // (before the name or after it: before it, it is out already when it is a secret that is known)
        return ["value=", "content="].iter().filter_map(|k| text[after..tag_end].find(k).map(|i| after + i + k.len())).min().map(|start| (start, value_length(&text[start..tag_end], &['>'])));
    }
    let empty = ["\r\n\r\n", "\n\n"].iter().filter_map(|e| text[after..].find(e).map(|i| after + i + e.len())).min()?;
    let end = ["\r\n--", "\n--"].iter().filter_map(|e| text[empty..].find(e)).min().unwrap_or(text.len() - empty);
    Some((empty, end))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn names_of_secrets() {
        for name in ["password", "Password2", "user[password]", "apiKey", "api_key", "X-Api-Key", "csrf-token", "ssn", "user_ssn", "SSN2", "private.key", "cardNumber", "credentials"] {
            assert!(is_secret(name), "{name}");
        }
        for name in ["", "className", "class_name", "pass", "key", "author", "é🫖", "session", "ss", "note"] {
            assert!(!is_secret(name), "{name}");
        }
    }

    #[test]
    fn text_that_nothing_can_read() {
        let none = Secrets::default();
        for (text, shown) in [
            (r#"{"email":"a@x.test","password":"hunter2"#, r#"{"email":"a@x.test","password":"••••••••"#),
            (r#"{"password" : "hun\"ter2",}"#, r#"{"password" : "••••••••",}"#),
            (r#"{"pwd":12345,"n":7"#, r#"{"pwd":••••••••,"n":7"#),
            (r#"{"tokens":["one","hunter2"],"x":"#, r#"{"tokens":••••••••"#),
            (r#"{"fn":"sign_in","args":["me","hunter2"]"#, r#"{"fn":"sign_in","args":••••••••"#),
            ("email=a%40x.test&user%5Bpassword%5D=hunter2&page=2", "email=a%40x.test&user%5Bpassword%5D=••••••••&page=2"),
            ("http://localhost/reset?token=hunter2#top", "http://localhost/reset?token=••••••••"),
            ("/next?access_token=hunter2", "/next?access_token=••••••••"),
            ("connect to postgres://ann:hunter2@db.test:5432/x failed", "connect to postgres://••••••••@db.test:5432/x failed"),
            ("https://lyn.test:8443/a?b=c http://[::1]:80 http://a:", "https://lyn.test:8443/a?b=c http://[::1]:80 http://a:"),
            ("Authorization: Bearer hunter2\nx: y", "Authorization: ••••••••\nx: y"),
            ("password: hunter2, name: Ann", "password: ••••••••, name: Ann"),
            ("key: eyJhbGciOiJIUzI1NiJ9.eyJzdWIiOiIxIn0.c2lnbmF0dXJl done", "key: •••••••• done"),
            ("x $2y$04$abcdefghijk y $pbkdf2-sha256$1$aa$bb", "x •••••••• y ••••••••"),
            (r#"<input type="hidden" name="csrf_token" value="hunter2"><meta name='api-key' content='hunter2'><b>Hi</b>"#, r#"<input type="hidden" name="csrf_token" value="••••••••"><meta name='api-key' content='••••••••'><b>Hi</b>"#),
            (r#"<input name="csrf_token"><b>Hi</b> value="7""#, r#"<input name="csrf_token"><b>Hi</b> value="7""#),
            ("--b\r\nContent-Disposition: form-data; name=\"email\"\r\n\r\na@x.test\r\n--b\r\nContent-Disposition: form-data; name=\"password\"\r\nContent-Type: text/plain\r\n\r\nhunter2\r\n--b--\r\n", "--b\r\nContent-Disposition: form-data; name=\"email\"\r\n\r\na@x.test\r\n--b\r\nContent-Disposition: form-data; name=\"password\"\r\nContent-Type: text/plain\r\n\r\n••••••••\r\n--b--\r\n"),
            ("name=\"password\"\n\nhunter2", "name=\"password\"\n\n••••••••"),
            // What isn't one stays
            ("note: a = b\nplain text ☕, a password is needed", "note: a = b\nplain text ☕, a password is needed"),
            ("a.eyJ.b eyJ.x é:🫖 = $2 $20 \"", "a.eyJ.b eyJ.x é:🫖 = $2 $20 \""),
            ("password=", "password="), ("token:", "token:"), ("", ""), ("é", "é"), ("name=", "name="),
        ] {
            assert_eq!(none.redact(text), shown, "{text}");
        }
        // Cut off anywhere, it neither panics nor shows the end of a secret that began
        let all = "é {\"password\":\"hunter2-Zoë\\\" x\"} &token=hunter2-é&b='🫖' <input name='pwd' value='hunter2'> https://a:hunter2@b";
        for (i, _) in all.char_indices() {
            assert!(!none.redact(&all[..i]).contains("hunter2"), "{}", &all[..i]);
        }
    }

    #[test]
    fn a_value_that_was_taken_out_once() {
        let mut s = Secrets::default();
        let secret = "hunter2-Zoë \"x\" & y";
        s.collect(&Json::parse(r#"{"user":{"Token":{"value":"in there"}},"pwd":[12345,7,null,true,""],"cvv":"123","name":"Ann","deep":[[[[[[[[{"secret":"far down"}]]]]]]]]}"#).unwrap(), "");
        s.collect(&Json::from(secret), "password");
        for form in [secret.to_string(), crate::native::rt::url_encode(secret), crate::native::rt::url_encode(secret).replace("%20", "+"), Json::from(secret).to_json_string().trim_matches('"').to_string(), crate::core::escape_html(secret)] {
            assert_eq!(s.forget(&format!("no {form}, or {form}")), format!("no {MASK}, or {MASK}"), "{form}");
        }
        assert_eq!(s.forget("in there, far down, 12345, 123, 7, Ann, true"), format!("{MASK}, {MASK}, {MASK}, 123, 7, Ann, true"), "short ones are in every text");
        assert!(s.has(&Json::from("123")) && s.has(&Json::Int(12345)) && s.has(&Json::from("$2b$12$x")) && !s.has(&Json::Int(7)) && !s.has(&Json::from("")) && !s.has(&Json::array()));
    }
}
