//! The items of a `.lynrs` file: its functions with their `#[route]`-like attributes, its types, its constants.

use super::ast::{Block, Span};
use super::parse::{is_ident_byte, skip_balanced, skip_literal, skip_trivia, Parser, SyntaxError};
use super::ty::{split_commas, strip_ref};
use crate::compiler::directives::{parse_leading_block, FunctionDirectives};

#[derive(Debug, Clone)]
pub struct Param {
    pub name: String,
    pub ty: String,
}

#[derive(Debug, Clone)]
pub struct Func {
    pub name: String,
    pub is_pub: bool,
    pub is_async: bool,
    pub generic: bool,
    pub params: Vec<Param>,
    pub ret: String,
    /// Where `fn` (or `pub`) is
    pub at: usize,
    pub body: Span,
    pub directives: FunctionDirectives,
    /// `#[rate_limit(..., by = "email")]`
    pub rate_by: bool,
    /// Of a function that returns markup
    pub code: Option<Block>,
}

#[derive(Debug, Clone)]
pub struct Item {
    pub kind: &'static str,
    pub name: String,
    pub is_pub: bool,
    pub at: usize,
    /// A struct's fields, an enum's variants (with "" for a plain one), a const's or an alias's type
    pub parts: Vec<(String, String)>,
    pub lifetimes_or_types: bool,
}

#[derive(Debug, Clone, Default)]
pub struct FileItems {
    pub path: String,
    pub source: String,
    pub funcs: Vec<Func>,
    pub items: Vec<Item>,
    /// Attributes that are Lyn's, not Rust's
    pub lyn_attrs: Vec<Span>,
    pub errors: Vec<SyntaxError>,
}

const LYN_ATTRS: &[&str] = &["route", "auth", "permission", "admin", "field", "rate_limit", "ratelimit", "middleware", "service"];

impl Func {
    /// `<Name />`
    pub fn is_component(&self) -> bool {
        strip_path(&self.ret) == "Node" && self.name.starts_with(|c: char| c.is_ascii_uppercase())
    }

    pub fn returns_markup(&self) -> bool {
        self.code.is_some()
    }
}

/// `lyn::core::Node` as `Node`
pub fn strip_path(t: &str) -> &str {
    if t.contains('<') { t } else { t.rsplit("::").next().unwrap_or(t).trim() }
}

/// Whether an attribute asks for a rate limit that counts by something.
fn by_other_than_address(attr: &str) -> bool {
    let Some(args) = attr.trim().strip_prefix("#[").map(|a| a.trim_start().trim_start_matches("lyn::")).and_then(|a| a.strip_prefix("rate_limit").or_else(|| a.strip_prefix("ratelimit"))) else { return false };
    let args = args.trim().trim_start_matches('(').trim_end_matches(']').trim_end().trim_end_matches(')');
    split_commas(args).iter().any(|a| a.split_once('=').is_some_and(|(n, v)| n.trim() == "by" && v.trim().trim_matches('"') != "ip"))
}

fn has_word(s: &str, w: &str) -> bool {
    s.split(|c: char| !(c.is_alphanumeric() || c == '_')).any(|x| x == w)
}

pub fn scan(path: &str, source: &str) -> FileItems {
    let mut f = FileItems { path: path.into(), source: source.into(), ..Default::default() };
    let b = source.as_bytes();
    let mut i = 0;
    let mut lead: Vec<&str> = Vec::new();
    let mut lead_attrs = false;
    let word = |p: usize| {
        let mut e = p;
        while e < b.len() && is_ident_byte(b[e]) {
            e += 1;
        }
        &source[p..e]
    };
    let mut next_id = 0;
    loop {
        // What is before an item: attributes and comments, of which some are directives
        while i < b.len() && b[i].is_ascii_whitespace() {
            if b[i] == b'\n' && source[i + 1..].trim_start_matches([' ', '\t']).starts_with('\n') && !lead_attrs {
                lead.clear(); // (a comment with an empty line after it isn't the item's)
            }
            i += 1;
        }
        if i >= b.len() {
            break;
        }
        if source[i..].starts_with("//") {
            let e = source[i..].find('\n').map_or(b.len(), |n| i + n);
            lead.push(&source[i..e]);
            i = e;
            continue;
        }
        if source[i..].starts_with("/*") {
            i = skip_trivia(b, i);
            continue;
        }
        if source[i..].starts_with("#[") || source[i..].starts_with("#![") {
            let open = i + source[i..].find('[').unwrap();
            let e = skip_balanced(b, open);
            let name = word(skip_trivia(b, open + 1));
            if LYN_ATTRS.contains(&name) {
                f.lyn_attrs.push(Span { start: i, end: e });
            }
            lead.push(&source[i..e]);
            lead_attrs = true;
            i = e;
            continue;
        }
        let at = i;
        let mut is_pub = false;
        if word(i) == "pub" {
            is_pub = true;
            i = skip_trivia(b, i + 3);
            if b.get(i) == Some(&b'(') {
                i = skip_balanced(b, i);
            }
            i = skip_trivia(b, i);
        }
        let mut is_async = false;
        let mut kw = word(i);
        while matches!(kw, "async" | "unsafe" | "extern" | "default") || (kw == "const" && word(skip_trivia(b, i + 5)) == "fn") {
            is_async |= kw == "async";
            i = skip_trivia(b, i + kw.len());
            if b.get(i) == Some(&b'"') {
                i = skip_trivia(b, skip_literal(b, i).unwrap_or(i + 1));
            }
            kw = word(i);
        }
        let leading = std::mem::take(&mut lead);
        lead_attrs = false;
        i = skip_trivia(b, i + kw.len());
        match kw {
            "fn" => {
                let name = word(i).to_string();
                i = skip_trivia(b, i + name.len());
                let generic = b.get(i) == Some(&b'<');
                while i < b.len() && b[i] != b'(' {
                    i += 1;
                }
                let close = skip_balanced(b, i);
                let mut params = Vec::new();
                for p in split_commas(&strip_comments(&source[(i + 1).min(b.len())..close.saturating_sub(1).max(i + 1).min(b.len())])) {
                    if let Some((n, t)) = p.split_once(':') {
                        params.push(Param { name: n.trim().trim_start_matches("mut ").trim().into(), ty: t.trim().into() });
                    } else if !p.is_empty() {
                        params.push(Param { name: p.into(), ty: String::new() });
                    }
                }
                let mut e = close;
                while e < b.len() && b[e] != b'{' && b[e] != b';' {
                    e += 1;
                }
                let head = strip_comments(&source[close.min(b.len())..e]);
                let ret = head.trim().strip_prefix("->").unwrap_or("").split(" where ").next().unwrap_or("").trim().to_string();
                let mut func = Func {
                    name,
                    is_pub,
                    is_async,
                    generic,
                    params,
                    ret,
                    at,
                    body: Span { start: e, end: e },
                    directives: parse_leading_block(&leading),
                    rate_by: leading.iter().any(|a| by_other_than_address(a)),
                    code: None,
                };
                if b.get(e) == Some(&b'{') {
                    if has_word(&func.ret, "Node") {
                        let mut p = Parser::new(source, e, next_id);
                        match p.block() {
                            Ok(code) => {
                                func.body = code.span;
                                func.code = Some(code);
                            }
                            Err(err) => {
                                f.errors.push(err);
                                func.body = Span { start: e, end: skip_balanced(b, e) };
                            }
                        }
                        next_id = p.last_id();
                    } else {
                        func.body = Span { start: e, end: skip_balanced(b, e) };
                    }
                }
                i = func.body.end.max(e + 1);
                f.funcs.push(func);
            }
            "struct" | "enum" | "const" | "static" | "type" | "trait" | "mod" | "union" => {
                if word(i) == "mut" {
                    i = skip_trivia(b, i + 3);
                }
                let name = word(i).to_string();
                i = skip_trivia(b, i + name.len());
                let mut item = Item { kind: "", name, is_pub, at, parts: vec![], lifetimes_or_types: b.get(i) == Some(&b'<') };
                item.kind = match kw {
                    "struct" => "struct",
                    "enum" => "enum",
                    "const" | "static" => "const",
                    "type" => "type",
                    _ => "other",
                };
                if item.kind == "const" {
                    if b.get(i) == Some(&b':') {
                        let e = i + source[i..].find('=').unwrap_or(0);
                        item.parts.push((String::new(), source[i + 1..e.max(i + 1)].trim().into()));
                    }
                    i = end_of(b, i, false);
                } else if item.kind == "type" {
                    let e = end_of(b, i, false);
                    if let Some(eq) = source[i..e].find('=') {
                        item.parts.push((String::new(), source[i + eq + 1..e - 1].trim().into()));
                    }
                    i = e;
                } else {
                    let mut e = i;
                    while e < b.len() && !matches!(b[e], b'{' | b';' | b'(') {
                        e += 1;
                    }
                    if b.get(e) == Some(&b'{') {
                        let end = skip_balanced(b, e);
                        let inside = strip_comments(&source[e + 1..end - 1]);
                        for p in split_commas(&inside) {
                            let p = strip_attrs(p);
                            if item.kind == "struct" {
                                if let Some((n, t)) = p.split_once(':') {
                                    let n = n.trim().rsplit([' ', ')']).next().unwrap_or("").to_string();
                                    item.parts.push((n, t.trim().to_string()));
                                }
                            } else if item.kind == "enum" {
                                let n: String = p.chars().take_while(|c| c.is_alphanumeric() || *c == '_').collect();
                                let data = p[n.len()..].trim();
                                let plain = data.is_empty() || data.starts_with('=');
                                item.parts.push((n, if plain { String::new() } else { data.to_string() }));
                            }
                        }
                        i = end;
                    } else {
                        if b.get(e) == Some(&b'(') && item.kind == "struct" {
                            item.kind = "other"; // struct Id(i64);
                        }
                        i = end_of(b, e, false);
                    }
                }
                f.items.push(item);
            }
            "use" => i = end_of(b, i, false),
            "impl" => i = end_of(b, i, true),
            "macro_rules" => i = end_of(b, i, true),
            _ => i = end_of(b, i.max(at + 1), true),
        }
    }
    f
}

/// The end of the item that goes on at `i`: after its `;`, or after its `{ ... }` when `block` ends it.
fn end_of(b: &[u8], mut i: usize, block: bool) -> usize {
    while i < b.len() {
        let t = skip_trivia(b, i);
        if t > i {
            i = t;
            continue;
        }
        match b[i] {
            b';' => return i + 1,
            b'{' => {
                i = skip_balanced(b, i);
                if block {
                    return i;
                }
            }
            b'(' | b'[' => i = skip_balanced(b, i),
            _ => i = skip_literal(b, i).filter(|_| matches!(b[i], b'"' | b'\'')).unwrap_or(i + 1),
        }
    }
    b.len()
}

fn strip_comments(s: &str) -> String {
    let b = s.as_bytes();
    let mut out = String::new();
    let mut i = 0;
    while i < b.len() {
        if s[i..].starts_with("//") || s[i..].starts_with("/*") {
            i = skip_trivia(b, i);
            out.push(' ');
            continue;
        }
        if b[i] == b'"' {
            let e = skip_literal(b, i).unwrap();
            out.push_str(&s[i..e]);
            i = e;
            continue;
        }
        let c = s[i..].chars().next().unwrap();
        out.push(if c == '\n' { ' ' } else { c });
        i += c.len_utf8();
    }
    out
}

fn strip_attrs(p: &str) -> &str {
    let mut p = p.trim();
    while p.starts_with("#[") {
        p = p[skip_balanced(p.as_bytes(), 1)..].trim_start();
    }
    p
}

/// Whether a parameter's type is the request rather than something a browser sends.
pub fn is_request(ty: &str) -> bool {
    matches!(strip_path(strip_ref(ty)), "Request")
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn finds_the_items_of_a_file() {
        let f = scan(
            "a.lynrs",
            r#"use std::fmt; // { not code
const LIMIT: i64 = 3;
/// A row
#[derive(Clone)]
pub struct Row { pub id: i64, #[allow(x)] name: Option<Vec<String>>, /* , */ }
enum Kind { A, B = 2 }
impl Row { fn x(&self) -> &'static str { "}" } }
#[route("GET", "/x")]
//lyn:permission a.b
pub fn Page(a: &str, rows: HashMap<String, i64>) -> Node {
    return (<p>It's {a}</p>);
}
pub fn load<'a>(x: &'a str) -> Result<i64, String> { Ok(1) }
"#,
        );
        assert!(f.errors.is_empty(), "{:?}", f.errors);
        assert_eq!(f.items.iter().map(|i| i.name.as_str()).collect::<Vec<_>>(), ["LIMIT", "Row", "Kind"]);
        assert_eq!(f.items[0].parts[0].1, "i64");
        assert_eq!(f.items[1].parts, [("id".into(), "i64".into()), ("name".into(), "Option<Vec<String>>".into())]);
        assert_eq!(f.items[2].parts.len(), 2);
        let page = &f.funcs[0];
        assert!(page.is_component() && page.code.is_some());
        assert_eq!(page.params[1].ty, "HashMap<String, i64>");
        assert_eq!(page.directives.route.as_ref().unwrap().path, "/x");
        assert_eq!(page.directives.permissions.len(), 1);
        assert_eq!((f.funcs[1].name.as_str(), f.funcs[1].ret.as_str()), ("load", "Result<i64, String>"));
        assert_eq!(f.lyn_attrs.len(), 1);
    }
}
