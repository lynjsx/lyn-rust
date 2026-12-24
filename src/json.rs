//! Zero-dependency RFC-8259 JSON parser and serializer with security hardening:
//! - Configurable nesting depth limit (`MAX_JSON_DEPTH = 64`, H-06)
//! - Safe `<script>` JSON escaping (`\u003c`, `\u003e`, `\u0026`, `\u2028`, `\u2029`, H-27)
//! - Invalid UTF-8 replacement with U+FFFD (`sanitize_utf8`, H-27)
//! - Insertion-order preserving object maps (`Vec<(String, Json)>`).

use std::collections::HashMap;
use std::fmt;

pub const MAX_JSON_DEPTH: usize = 64;

#[derive(Debug, Clone, Default, PartialEq)]
pub enum Json {
    #[default]
    Null,
    Bool(bool),
    Int(i64),
    Float(f64),
    Str(String),
    Array(Vec<Json>),
    Object(Vec<(String, Json)>),
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum JsonError {
    UnexpectedEof,
    UnexpectedChar(char, usize),
    MaxDepthExceeded,
    InvalidNumber(usize),
    InvalidEscape(usize),
    InvalidUnicode(usize),
    TrailingCharacters(usize),
}

impl fmt::Display for JsonError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            JsonError::UnexpectedEof => write!(f, "unexpected end of JSON input"),
            JsonError::UnexpectedChar(c, pos) => write!(f, "unexpected char '{}' at byte {}", c, pos),
            JsonError::MaxDepthExceeded => write!(f, "JSON nesting depth exceeded maximum ({})", MAX_JSON_DEPTH),
            JsonError::InvalidNumber(pos) => write!(f, "invalid JSON number at byte {}", pos),
            JsonError::InvalidEscape(pos) => write!(f, "invalid JSON escape at byte {}", pos),
            JsonError::InvalidUnicode(pos) => write!(f, "invalid JSON unicode escape at byte {}", pos),
            JsonError::TrailingCharacters(pos) => write!(f, "trailing characters in JSON at byte {}", pos),
        }
    }
}

impl std::error::Error for JsonError {}

/// The members of an object while it is built. From 16 on their places are kept in a map (hashed with a
/// key of this process), so that an object with very many keys, as a request can hold, costs no time.
#[derive(Default)]
struct Members {
    entries: Vec<(String, Json)>,
    places: HashMap<String, usize>,
}

impl Members {
    fn insert(&mut self, key: String, val: Json) {
        if self.entries.len() >= 16 && self.places.is_empty() {
            self.places = self.entries.iter().enumerate().map(|(i, (k, _))| (k.clone(), i)).collect();
        }
        let at = if self.places.is_empty() {
            self.entries.iter().position(|(k, _)| *k == key)
        } else {
            self.places.get(&key).copied()
        };
        match at {
            Some(i) => self.entries[i].1 = val,
            None => {
                if !self.places.is_empty() {
                    self.places.insert(key.clone(), self.entries.len());
                }
                self.entries.push((key, val));
            }
        }
    }
}

impl Json {
    pub fn object() -> Self {
        Json::Object(Vec::new())
    }

    pub fn array() -> Self {
        Json::Array(Vec::new())
    }

    pub fn from_pairs<I, K>(pairs: I) -> Self
    where
        I: IntoIterator<Item = (K, Json)>,
        K: Into<String>,
    {
        let mut obj = Members::default();
        for (k, v) in pairs {
            obj.insert(k.into(), v);
        }
        Json::Object(obj.entries)
    }

    /// Sets a member of an object; `Null` becomes one. A value of another kind has no members: it stays, and the log says so.
    pub fn insert(&mut self, key: impl Into<String>, val: Json) {
        if self.is_null() {
            *self = Json::object();
        }
        if !matches!(self, Json::Object(_)) {
            eprintln!("[lyn] Json: this isn't an object, so \"{}\" isn't set", key.into());
        } else if let Json::Object(entries) = self {
            let k = key.into();
            if let Some(entry) = entries.iter_mut().find(|(ek, _)| ek == &k) {
                entry.1 = val;
            } else {
                entries.push((k, val));
            }
        }
    }

    /// Adds an item to a list; `Null` becomes one. A value of another kind stays, and the log says so.
    pub fn push(&mut self, val: Json) {
        if self.is_null() {
            *self = Json::Array(Vec::new());
        }
        match self {
            Json::Array(items) => items.push(val),
            _ => eprintln!("[lyn] Json: this isn't a list, so nothing is added"),
        }
    }

    pub fn get(&self, key: &str) -> Option<&Json> {
        if let Json::Object(entries) = self {
            entries.iter().find(|(k, _)| k == key).map(|(_, v)| v)
        } else {
            None
        }
    }

    pub fn get_mut(&mut self, key: &str) -> Option<&mut Json> {
        if let Json::Object(entries) = self {
            entries.iter_mut().find(|(k, _)| k == key).map(|(_, v)| v)
        } else {
            None
        }
    }

    pub fn remove(&mut self, key: &str) -> Option<Json> {
        if let Json::Object(entries) = self {
            if let Some(idx) = entries.iter().position(|(k, _)| k == key) {
                return Some(entries.remove(idx).1);
            }
        }
        None
    }

    pub fn is_null(&self) -> bool {
        matches!(self, Json::Null)
    }

    pub fn as_bool(&self) -> Option<bool> {
        match self {
            Json::Bool(b) => Some(*b),
            _ => None,
        }
    }

    pub fn as_i64(&self) -> Option<i64> {
        match self {
            Json::Int(n) => Some(*n),
            Json::Float(n) if n.fract() == 0.0 && *n >= i64::MIN as f64 && *n < i64::MAX as f64 => Some(*n as i64),
            _ => None,
        }
    }

    pub fn as_f64(&self) -> Option<f64> {
        match self {
            Json::Float(n) => Some(*n),
            Json::Int(n) => Some(*n as f64),
            _ => None,
        }
    }

    pub fn as_str(&self) -> Option<&str> {
        match self {
            Json::Str(s) => Some(s.as_str()),
            _ => None,
        }
    }

    pub fn as_array(&self) -> Option<&[Json]> {
        match self {
            Json::Array(a) => Some(a.as_slice()),
            _ => None,
        }
    }

    pub fn as_object(&self) -> Option<&[(String, Json)]> {
        match self {
            Json::Object(o) => Some(o.as_slice()),
            _ => None,
        }
    }

    /// The same for JavaScript, which would round a whole number past 2^53: that one is a text.
    pub(crate) fn for_a_page(self) -> Json {
        match self {
            Json::Int(n) if n.unsigned_abs() > 1 << 53 => Json::Str(n.to_string()),
            Json::Array(all) => Json::Array(all.into_iter().map(Json::for_a_page).collect()),
            Json::Object(all) => Json::Object(all.into_iter().map(|(k, v)| (k, v.for_a_page())).collect()),
            v => v,
        }
    }

    pub fn to_string_value(&self) -> String {
        match self {
            Json::Null => String::new(),
            Json::Bool(true) => "true".to_string(),
            Json::Bool(false) => "false".to_string(),
            Json::Int(n) => n.to_string(),
            Json::Float(n) => {
                if n.is_finite() {
                    if n.fract() == 0.0 {
                        format!("{:.1}", n)
                    } else {
                        format!("{}", n)
                    }
                } else {
                    "0".to_string()
                }
            }
            Json::Str(s) => s.clone(),
            Json::Array(_) | Json::Object(_) => self.to_json_string(),
        }
    }

    pub fn parse(input: &str) -> Result<Json, JsonError> {
        Self::parse_with_depth(input, MAX_JSON_DEPTH)
    }

    pub fn parse_with_depth(input: &str, max_depth: usize) -> Result<Json, JsonError> {
        let mut p = Parser {
            text: input,
            bytes: input.as_bytes(),
            pos: 0,
            max_depth,
        };
        let val = p.parse_value(0)?;
        p.skip_ws();
        if p.pos < p.bytes.len() {
            return Err(JsonError::TrailingCharacters(p.pos));
        }
        Ok(val)
    }

    pub fn to_json_string(&self) -> String {
        let mut out = String::new();
        self.write_json(&mut out, false);
        out
    }

    /// Serializes JSON safely for embedding inside HTML `<script>` elements (H-27):
    /// escapes `<`, `>`, `&`, `'`, U+2028, and U+2029.
    pub fn to_script_json(&self) -> String {
        let mut out = String::new();
        self.write_json(&mut out, true);
        out
    }

    fn write_json(&self, out: &mut String, script_safe: bool) {
        match self {
            Json::Null => out.push_str("null"),
            Json::Bool(true) => out.push_str("true"),
            Json::Bool(false) => out.push_str("false"),
            Json::Int(n) => out.push_str(&n.to_string()),
            Json::Float(n) => {
                if n.is_finite() {
                    out.push_str(&format!("{}", n));
                } else {
                    out.push_str("null");
                }
            }
            Json::Str(s) => write_json_str(out, s, script_safe),
            Json::Array(items) => {
                out.push('[');
                for (i, item) in items.iter().enumerate() {
                    if i > 0 {
                        out.push(',');
                    }
                    item.write_json(out, script_safe);
                }
                out.push(']');
            }
            Json::Object(entries) => {
                out.push('{');
                for (i, (k, v)) in entries.iter().enumerate() {
                    if i > 0 {
                        out.push(',');
                    }
                    write_json_str(out, k, script_safe);
                    out.push(':');
                    v.write_json(out, script_safe);
                }
                out.push('}');
            }
        }
    }
}

pub fn write_json_str(out: &mut String, s: &str, script_safe: bool) {
    out.push('"');
    for ch in s.chars() {
        match ch {
            '"' => out.push_str("\\\""),
            '\\' => out.push_str("\\\\"),
            '\x08' => out.push_str("\\b"),
            '\x0c' => out.push_str("\\f"),
            '\n' => out.push_str("\\n"),
            '\r' => out.push_str("\\r"),
            '\t' => out.push_str("\\t"),
            '<' if script_safe => out.push_str("\\u003c"),
            '>' if script_safe => out.push_str("\\u003e"),
            '&' if script_safe => out.push_str("\\u0026"),
            '\'' if script_safe => out.push_str("\\u0027"),
            '\u{2028}' => out.push_str("\\u2028"),
            '\u{2029}' => out.push_str("\\u2029"),
            c if (c as u32) < 0x20 => {
                out.push_str(&format!("\\u{:04x}", c as u32));
            }
            c => out.push(c),
        }
    }
    out.push('"');
}

/// Escapes raw JSON text for embedding inside an HTML `<script>` element (H-27).
pub fn escape_script_json(raw_json: &str) -> String {
    let mut out = String::with_capacity(raw_json.len() + 16);
    for ch in raw_json.chars() {
        match ch {
            '<' => out.push_str("\\u003c"),
            '>' => out.push_str("\\u003e"),
            '&' => out.push_str("\\u0026"),
            '\u{2028}' => out.push_str("\\u2028"),
            '\u{2029}' => out.push_str("\\u2029"),
            c => out.push(c),
        }
    }
    out
}

/// Converts arbitrary bytes to UTF-8 replacing invalid sequences with U+FFFD (H-27).
pub fn sanitize_utf8(bytes: &[u8]) -> String {
    String::from_utf8_lossy(bytes).into_owned()
}

/// `json["name"]`: Null when there is none.
impl std::ops::Index<&str> for Json {
    type Output = Json;
    fn index(&self, key: &str) -> &Json {
        self.get(key).unwrap_or(&Json::Null)
    }
}

/// `json[0]`: Null past the end.
impl std::ops::Index<usize> for Json {
    type Output = Json;
    fn index(&self, i: usize) -> &Json {
        self.as_array().and_then(|a| a.get(i)).unwrap_or(&Json::Null)
    }
}

impl From<bool> for Json {
    fn from(v: bool) -> Self {
        Json::Bool(v)
    }
}
impl From<i64> for Json {
    fn from(v: i64) -> Self {
        Json::Int(v)
    }
}
impl From<i32> for Json {
    fn from(v: i32) -> Self {
        Json::Int(v as i64)
    }
}
impl From<usize> for Json {
    fn from(v: usize) -> Self {
        Json::Int(v as i64)
    }
}
impl From<f64> for Json {
    fn from(v: f64) -> Self {
        Json::Float(v)
    }
}
impl From<&str> for Json {
    fn from(v: &str) -> Self {
        Json::Str(v.to_string())
    }
}
impl From<String> for Json {
    fn from(v: String) -> Self {
        Json::Str(v)
    }
}
impl<T: Into<Json>> From<Vec<T>> for Json {
    fn from(v: Vec<T>) -> Self {
        Json::Array(v.into_iter().map(Into::into).collect())
    }
}
impl<T: Into<Json>> From<Option<T>> for Json {
    fn from(v: Option<T>) -> Self {
        match v {
            Some(x) => x.into(),
            None => Json::Null,
        }
    }
}

struct Parser<'a> {
    text: &'a str,
    bytes: &'a [u8],
    pos: usize,
    max_depth: usize,
}

impl<'a> Parser<'a> {
    fn skip_ws(&mut self) {
        while self.pos < self.bytes.len() {
            match self.bytes[self.pos] {
                b' ' | b'\t' | b'\r' | b'\n' => self.pos += 1,
                _ => break,
            }
        }
    }

    fn peek(&self) -> Option<u8> {
        self.bytes.get(self.pos).copied()
    }

    fn parse_value(&mut self, depth: usize) -> Result<Json, JsonError> {
        self.skip_ws();
        let b = self.peek().ok_or(JsonError::UnexpectedEof)?;
        match b {
            b'n' => self.parse_literal(b"null", Json::Null),
            b't' => self.parse_literal(b"true", Json::Bool(true)),
            b'f' => self.parse_literal(b"false", Json::Bool(false)),
            b'"' => self.parse_string().map(Json::Str),
            b'[' => self.parse_array(depth),
            b'{' => self.parse_object(depth),
            b'-' | b'0'..=b'9' => self.parse_number(),
            other => Err(JsonError::UnexpectedChar(other as char, self.pos)),
        }
    }

    fn parse_literal(&mut self, expected: &[u8], value: Json) -> Result<Json, JsonError> {
        if self.bytes[self.pos..].starts_with(expected) {
            self.pos += expected.len();
            Ok(value)
        } else {
            Err(JsonError::UnexpectedChar(self.bytes[self.pos] as char, self.pos))
        }
    }

    fn parse_array(&mut self, depth: usize) -> Result<Json, JsonError> {
        if depth >= self.max_depth {
            return Err(JsonError::MaxDepthExceeded);
        }
        self.pos += 1; // '['
        let mut items = Vec::new();
        self.skip_ws();
        if self.peek() == Some(b']') {
            self.pos += 1;
            return Ok(Json::Array(items));
        }
        loop {
            items.push(self.parse_value(depth + 1)?);
            self.skip_ws();
            match self.peek() {
                Some(b',') => self.pos += 1,
                Some(b']') => {
                    self.pos += 1;
                    return Ok(Json::Array(items));
                }
                Some(c) => return Err(JsonError::UnexpectedChar(c as char, self.pos)),
                None => return Err(JsonError::UnexpectedEof),
            }
        }
    }

    fn parse_object(&mut self, depth: usize) -> Result<Json, JsonError> {
        if depth >= self.max_depth {
            return Err(JsonError::MaxDepthExceeded);
        }
        self.pos += 1; // '{'
        let mut obj = Members::default();
        self.skip_ws();
        if self.peek() == Some(b'}') {
            self.pos += 1;
            return Ok(Json::Object(obj.entries));
        }
        loop {
            self.skip_ws();
            if self.peek() != Some(b'"') {
                return match self.peek() {
                    Some(c) => Err(JsonError::UnexpectedChar(c as char, self.pos)),
                    None => Err(JsonError::UnexpectedEof),
                };
            }
            let key = self.parse_string()?;
            self.skip_ws();
            if self.peek() != Some(b':') {
                return match self.peek() {
                    Some(c) => Err(JsonError::UnexpectedChar(c as char, self.pos)),
                    None => Err(JsonError::UnexpectedEof),
                };
            }
            self.pos += 1;
            let val = self.parse_value(depth + 1)?;
            obj.insert(key, val);
            self.skip_ws();
            match self.peek() {
                Some(b',') => self.pos += 1,
                Some(b'}') => {
                    self.pos += 1;
                    return Ok(Json::Object(obj.entries));
                }
                Some(c) => return Err(JsonError::UnexpectedChar(c as char, self.pos)),
                None => return Err(JsonError::UnexpectedEof),
            }
        }
    }

    fn parse_string(&mut self) -> Result<String, JsonError> {
        self.pos += 1; // '"'
        let mut out = String::new();
        loop {
            // All that is itself, at once: what ends it is ASCII, so these are whole characters
            let start = self.pos;
            while self.bytes.get(self.pos).is_some_and(|&b| b >= 0x20 && b != b'"' && b != b'\\') {
                self.pos += 1;
            }
            out.push_str(&self.text[start..self.pos]);
            let b = *self.bytes.get(self.pos).ok_or(JsonError::UnexpectedEof)?;
            if b == b'"' {
                self.pos += 1;
                return Ok(out);
            }
            if b == b'\\' {
                self.pos += 1;
                let esc = *self.bytes.get(self.pos).ok_or(JsonError::UnexpectedEof)?;
                self.pos += 1;
                match esc {
                    b'"' => out.push('"'),
                    b'\\' => out.push('\\'),
                    b'/' => out.push('/'),
                    b'b' => out.push('\x08'),
                    b'f' => out.push('\x0c'),
                    b'n' => out.push('\n'),
                    b'r' => out.push('\r'),
                    b't' => out.push('\t'),
                    b'u' => {
                        let code = self.parse_hex4()?;
                        if (0xD800..=0xDBFF).contains(&code) {
                            if self.bytes[self.pos..].starts_with(b"\\u") {
                                self.pos += 2;
                                let low = self.parse_hex4()?;
                                if (0xDC00..=0xDFFF).contains(&low) {
                                    let combined = 0x10000 + (((code as u32 - 0xD800) << 10) | (low as u32 - 0xDC00));
                                    let ch = char::from_u32(combined).ok_or(JsonError::InvalidUnicode(self.pos))?;
                                    out.push(ch);
                                    continue;
                                }
                            }
                            return Err(JsonError::InvalidUnicode(self.pos));
                        }
                        let ch = char::from_u32(code as u32).ok_or(JsonError::InvalidUnicode(self.pos))?;
                        out.push(ch);
                    }
                    _ => return Err(JsonError::InvalidEscape(self.pos)),
                }
            } else {
                return Err(JsonError::UnexpectedChar(b as char, self.pos));
            }
        }
    }

    fn parse_hex4(&mut self) -> Result<u16, JsonError> {
        if self.pos + 4 > self.bytes.len() {
            return Err(JsonError::UnexpectedEof);
        }
        let digits = &self.bytes[self.pos..self.pos + 4];
        // (a number may have a sign, this has none)
        let slice = std::str::from_utf8(digits).ok().filter(|_| digits.iter().all(u8::is_ascii_hexdigit)).ok_or(JsonError::InvalidUnicode(self.pos))?;
        let val = u16::from_str_radix(slice, 16).map_err(|_| JsonError::InvalidUnicode(self.pos))?;
        self.pos += 4;
        Ok(val)
    }

    fn parse_number(&mut self) -> Result<Json, JsonError> {
        let start = self.pos;
        if self.peek() == Some(b'-') {
            self.pos += 1;
        }
        match self.peek() {
            Some(b'0') => self.pos += 1,
            Some(b'1'..=b'9') => {
                while matches!(self.peek(), Some(b'0'..=b'9')) {
                    self.pos += 1;
                }
            }
            _ => return Err(JsonError::InvalidNumber(start)),
        }
        let mut is_float = false;
        if self.peek() == Some(b'.') {
            is_float = true;
            self.pos += 1;
            if !matches!(self.peek(), Some(b'0'..=b'9')) {
                return Err(JsonError::InvalidNumber(start));
            }
            while matches!(self.peek(), Some(b'0'..=b'9')) {
                self.pos += 1;
            }
        }
        if matches!(self.peek(), Some(b'e' | b'E')) {
            is_float = true;
            self.pos += 1;
            if matches!(self.peek(), Some(b'+' | b'-')) {
                self.pos += 1;
            }
            if !matches!(self.peek(), Some(b'0'..=b'9')) {
                return Err(JsonError::InvalidNumber(start));
            }
            while matches!(self.peek(), Some(b'0'..=b'9')) {
                self.pos += 1;
            }
        }
        let raw = std::str::from_utf8(&self.bytes[start..self.pos])
            .map_err(|_| JsonError::InvalidNumber(start))?;
        if is_float {
            let f: f64 = raw.parse().map_err(|_| JsonError::InvalidNumber(start))?;
            Ok(Json::Float(f))
        } else if let Ok(i) = raw.parse::<i64>() {
            Ok(Json::Int(i))
        } else {
            let f: f64 = raw.parse().map_err(|_| JsonError::InvalidNumber(start))?;
            Ok(Json::Float(f))
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn roundtrip_and_script_escaping() {
        let mut obj = Json::object();
        obj.insert("html", Json::from("</script><b>&'\u{2028}\u{2029}"));
        obj.insert("count", Json::Int(42));
        let script = obj.to_script_json();
        assert!(!script.contains("</script>"));
        assert!(script.contains("\\u003c/script\\u003e"));
        assert!(script.contains("\\u0026"));
        assert!(script.contains("\\u2028"));
        assert!(script.contains("\\u2029"));
        let parsed = Json::parse(&script).unwrap();
        assert_eq!(parsed.get("count").and_then(|v| v.as_i64()), Some(42));
        assert_eq!(parsed.get("html").and_then(|v| v.as_str()), Some("</script><b>&'\u{2028}\u{2029}"));
    }

    /// A long text in another alphabet takes no longer than one in English.
    #[test]
    fn long_texts_of_any_alphabet() {
        for (one, n) in [("é", 1_000_000), ("🫖", 500_000), ("a", 2_000_000), ("\\u00e9", 300_000), ("\\ud83e\\uded6", 150_000), ("日\\n", 400_000)] {
            let start = std::time::Instant::now();
            let j = Json::parse(&format!("[\"{}\",\"é\"]", one.repeat(n))).unwrap();
            assert!(j[0].as_str().unwrap().chars().count() >= n && j[1].as_str() == Some("é"));
            assert!(start.elapsed().as_secs() < 5, "{one}: {:?}", start.elapsed());
        }
        for (wrong, at) in [("\"é", None), ("\"é\n\"", Some(3)), ("\"é\u{0}\"", Some(3)), ("\"\\", None), ("\"é\\x\"", None), ("\"\\u+12f\"", None), ("\"\\u00é\"", None)] {
            match (Json::parse(wrong), at) {
                (Err(JsonError::UnexpectedChar(_, p)), Some(at)) => assert_eq!(p, at, "{wrong:?}"),
                (Err(_), None) => {}
                (r, _) => panic!("{wrong:?}: {r:?}"),
            }
        }
    }

    #[test]
    fn a_key_or_an_item_never_replaces_a_value_of_another_kind() {
        let (mut member, mut item) = (Json::Null, Json::Null);
        member.insert("a", Json::from(1));
        item.push(Json::from(1));
        assert_eq!((member.to_json_string(), item.to_json_string()), ("{\"a\":1}".to_string(), "[1]".to_string()));
        member.push(Json::from(2));
        item.insert("k", Json::from(2));
        assert_eq!((member.to_json_string(), item.to_json_string()), ("{\"a\":1}".to_string(), "[1]".to_string()));
    }

    #[test]
    fn enforces_max_nesting_depth() {
        let deep = "[".repeat(65) + &"]".repeat(65);
        assert_eq!(Json::parse(&deep), Err(JsonError::MaxDepthExceeded));
        let ok = "[".repeat(64) + &"]".repeat(64);
        assert!(Json::parse(&ok).is_ok());
    }

    #[test]
    fn sanitizes_invalid_utf8() {
        let bad = b"hello\xffworld";
        assert_eq!(sanitize_utf8(bad), "hello\u{FFFD}world");
    }

    #[test]
    fn whole_numbers_at_the_edges() {
        let n = |s: &str| Json::parse(s).unwrap().as_i64();
        assert_eq!((n("9223372036854775807"), n("-9223372036854775808"), n("7.0"), n("1e3")), (Some(i64::MAX), Some(i64::MIN), Some(7), Some(1000)));
        // (the first is one more than there is)
        assert_eq!((n("9223372036854775808"), n("1e300"), n("7.5"), n("\"7\"")), (None, None, None, None));
    }
}
