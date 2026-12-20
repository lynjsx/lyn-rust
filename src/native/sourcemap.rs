//! Where browser code comes from. `emit.rs` marks the statements it writes with their place in the `.lynrs` file;
//! `strip` takes the marks out, and `debug` makes a source map of them, for `lynrs serve` only.
//!
//! A mark is `\x02` place `\x02`. Without a place, it only says that a new line starts here. (A string in the
//! JavaScript has no such character: it is escaped there.)

use super::ast::Span;

const MARK: char = '\u{2}';

pub fn mark(at: usize) -> String {
    format!("{MARK}{at}{MARK}")
}

pub const LINE: &str = "\u{2}\u{2}";

/// The mark at the start of some code, and the rest.
pub fn split(js: &str) -> (&str, &str) {
    match js.strip_prefix(MARK).and_then(|r| r.find(MARK)) {
        Some(n) => js.split_at(n + 2),
        None => ("", js),
    }
}

/// The code as it goes to visitors.
pub fn strip(js: &str) -> String {
    js.split(MARK).step_by(2).collect()
}

/// The code of one component with a line for each marked statement, and the map of these lines to its `.lynrs` file.
///
/// Of the text of that file, the map has the event handlers (`shown`), which are in the page anyway: the rest can be code
/// of the server, and pages of `lynrs serve` can get to others. An editor has the file itself.
pub fn debug(marked: &str, name: &str, path: &str, source: &str, shown: &[Span]) -> String {
    let mut lines: Vec<(String, Option<usize>)> = vec![(String::new(), None)];
    for (i, part) in marked.split(MARK).enumerate() {
        if i % 2 == 1 {
            if lines.last().unwrap().0.trim().is_empty() {
                lines.pop();
            }
            lines.push((String::new(), part.parse().ok()));
            continue;
        }
        for (n, text) in part.split('\n').enumerate() {
            if n > 0 {
                lines.push((String::new(), None));
            }
            lines.last_mut().unwrap().0.push_str(text);
        }
    }
    let (mut mappings, mut was) = (Vec::new(), (0, 0));
    for (_, at) in &lines {
        mappings.push(at.map_or(String::new(), |at| {
            let before = &source[..at];
            let start = before.rfind('\n').map_or(0, |n| n + 1);
            let now = (before.matches('\n').count() as i64, source[start..at].encode_utf16().count() as i64);
            let segment = [0, 0, now.0 - was.0, now.1 - was.1].iter().map(|n| vlq(*n)).collect::<String>();
            was = now;
            segment
        }));
    }
    let text: String = source
        .char_indices()
        .map(|(i, c)| if c == '\n' || c == '\r' || shown.iter().any(|s| i >= s.start && i < s.end) { c.to_string() } else { " ".repeat(c.len_utf16()) })
        .collect();
    let map = super::rt::object(vec![
        ("version", 3i64.into()),
        ("sources", crate::json::Json::Array(vec![format!("file:///{}", address(path)).into()])),
        ("sourcesContent", crate::json::Json::Array(vec![text.into()])),
        ("names", crate::json::Json::Array(vec![])),
        ("mappings", mappings.join(";").into()),
    ]);
    let code: Vec<String> = lines.into_iter().map(|l| l.0).collect();
    format!(
        "{}\n//# sourceURL=lyn:///{}.{}.js\n//# sourceMappingURL=data:application/json;charset=utf-8;base64,{}\n",
        code.join("\n").trim_end(),
        address(path),
        name,
        crate::crypto::base64_encode(map.to_json_string().as_bytes())
    )
}

/// A path in an address.
fn address(path: &str) -> String {
    path.bytes().map(|b| if b.is_ascii_alphanumeric() || b"/._-~".contains(&b) { (b as char).to_string() } else { format!("%{b:02X}") }).collect()
}

fn vlq(n: i64) -> String {
    const DIGITS: &[u8] = b"ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789+/";
    let mut v = if n < 0 { (-n) << 1 | 1 } else { n << 1 };
    let mut out = String::new();
    loop {
        let more = v >> 5 > 0;
        out.push(DIGITS[(v & 31 | if more { 32 } else { 0 }) as usize] as char);
        v >>= 5;
        if !more {
            return out;
        }
    }
}
