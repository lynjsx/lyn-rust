//! What the code of a demo may be made of, checked before Cargo sees it.
//!
//! Rust runs code while it compiles (`include!` reads any file into the program, `env!` a variable, `asm!` and the
//! attributes of the linker put anything into it) and has ways around the language's own rules. So this isn't a list of
//! what is harmful, but of what a component needs: its attributes, macros and the parts of `std` that only compute.
//! What the program does when it runs is up to the system (`confine`); this is the layer before it.

/// Attributes. (Lyn's own, such as `#[route]`, are gone by now: this is the Rust that was made from the `.lynrs` file.)
const ATTRIBUTES: &[&str] = &["allow", "cold", "default", "deny", "deprecated", "derive", "doc", "expect", "inline", "must_use", "non_exhaustive", "repr", "warn"];
const MACROS: &[&str] = &[
    "assert", "assert_eq", "assert_ne", "concat", "cx", "debug_assert", "debug_assert_eq", "debug_assert_ne", "eprint", "eprintln", "format", "format_args", "matches", "panic", "print",
    "println", "stringify", "todo", "unimplemented", "unreachable", "vec", "write", "writeln",
];
/// Modules of `std`, `core` and `alloc`.
const STD: &[&str] = &[
    "any", "array", "ascii", "borrow", "boxed", "cell", "char", "clone", "cmp", "collections", "convert", "default", "error", "f32", "f64", "fmt", "hash", "i128", "i16", "i32", "i64", "i8",
    "isize", "iter", "marker", "mem", "num", "ops", "option", "primitive", "rc", "result", "slice", "str", "string", "sync", "time", "u128", "u16", "u32", "u64", "u8", "usize", "vec",
];
/// Names of the library, and of what is generated.
const LYN: &[&str] = &["Json", "Node", "Request", "Response", "RpcError", "admin", "cx", "dates", "rt"];
/// What is never there, whatever is around it.
const NEVER: &[&str] = &[
    "asm", "extern", "global_asm", "include_bytes", "include_str", "macro", "macro_rules", "naked_asm", "option_env", "unsafe",
];

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Token<'a> {
    Name(&'a str),
    Sign(u8),
    /// A text, a character or a number
    Value,
}
use Token::{Name, Sign};

/// The tokens of Rust code, as its compiler reads them; `None` for what it wouldn't read either.
fn tokens(code: &str) -> Option<Vec<Token<'_>>> {
    let b = code.as_bytes();
    let at = |i: usize| b.get(i).copied().unwrap_or(0);
    let letter = |i: usize| code[i..].chars().next().filter(|c| c.is_alphanumeric() || *c == '_');
    let name_end = |mut i: usize| {
        while let Some(c) = (i < b.len()).then(|| letter(i)).flatten() {
            i += c.len_utf8();
        }
        i
    };
    // The end of a text that begins with the quote at `i`
    let quoted = |mut i: usize, quote: u8| {
        i += 1;
        while i < b.len() && b[i] != quote {
            i += if b[i] == b'\\' { 2 } else { 1 };
        }
        (i < b.len()).then_some(i + 1)
    };
    // The same of a raw one, whose `#`s begin at `i`
    let raw = |i: usize| {
        let marks = b[i..].iter().take_while(|c| **c == b'#').count();
        if at(i + marks) != b'"' {
            return None;
        }
        let end = format!("\"{}", "#".repeat(marks));
        code[i + marks + 1..].find(&end).map(|n| i + marks + 1 + n + end.len())
    };
    let (mut i, mut out) = (0, Vec::new());
    while i < b.len() {
        if b[i..].starts_with(b"//") {
            i += b[i..].iter().position(|c| *c == b'\n').unwrap_or(b.len() - i);
        } else if b[i..].starts_with(b"/*") {
            let mut depth = 1;
            i += 2;
            while depth > 0 {
                match (at(i), at(i + 1)) {
                    (b'/', b'*') => (depth, i) = (depth + 1, i + 2),
                    (b'*', b'/') => (depth, i) = (depth - 1, i + 2),
                    _ if i >= b.len() => return None,
                    _ => i += 1,
                }
            }
        } else if b[i] == b'"' {
            i = quoted(i, b'"')?;
            out.push(Token::Value);
        } else if b[i] == b'\'' {
            let next = code[i + 1..].chars().next()?;
            if next != '\\' && at(i + 1 + next.len_utf8()) != b'\'' && letter(i + 1).is_some() {
                i = name_end(i + 1); // a lifetime
            } else {
                i = quoted(i, b'\'')?;
                out.push(Token::Value);
            }
        } else if letter(i).is_some() {
            let end = name_end(i);
            let (name, next) = (&code[i..end], at(end));
            i = end;
            match (name, next) {
                ("b" | "c", b'"') => i = quoted(end, b'"')?,
                ("b", b'\'') => i = quoted(end, b'\'')?,
                ("br" | "cr", b'#' | b'"') | ("r", b'"') => i = raw(end)?,
                ("r", b'#') if at(end + 1) == b'#' || at(end + 1) == b'"' => i = raw(end)?,
                ("r", b'#') => {
                    i = name_end(end + 1);
                    out.push(Name(&code[end + 1..i]));
                    continue;
                }
                _ if name.starts_with(|c: char| c.is_ascii_digit()) => {}
                _ => {
                    out.push(Name(name));
                    continue;
                }
            }
            out.push(Token::Value);
        } else {
            let c = code[i..].chars().next()?;
            i += c.len_utf8();
            if c.is_ascii() && !c.is_ascii_whitespace() {
                out.push(Sign(c as u8));
            }
        }
    }
    Some(out)
}

/// What begins each part of a path after `x::`: one name, or those in the braces.
fn parts<'a>(t: &'a [Token<'a>]) -> Vec<Token<'a>> {
    if t.first() != Some(&Sign(b'{')) {
        return t.first().copied().into_iter().collect();
    }
    let (mut depth, mut first, mut out) = (0, false, Vec::new());
    for x in t {
        match x {
            Sign(b'{') => (depth, first) = (depth + 1, depth == 0),
            Sign(b'}') => depth -= 1,
            Sign(b',') if depth == 1 => first = true,
            _ if first => {
                out.push(*x);
                first = false;
            }
            _ => {}
        }
        if depth == 0 {
            break;
        }
    }
    out
}

/// Why this Rust can't be a demo's, if it can't.
pub(super) fn check(code: &str) -> Result<(), String> {
    let t = tokens(code).ok_or("its code can't be read")?;
    let get = |i: usize| t.get(i).copied();
    let not = |what: String| Err(format!("a demo may not use {}", what));
    for i in 0..t.len() {
        match t[i] {
            Sign(b'#') => {
                let inner = usize::from(get(i + 1) == Some(Sign(b'!')));
                if get(i + 1 + inner) != Some(Sign(b'[')) {
                    continue;
                }
                match get(i + 2 + inner) {
                    Some(Name(n)) if ATTRIBUTES.contains(&n) && !matches!(get(i + 3 + inner), Some(Sign(b':'))) => {}
                    Some(Name(n)) => return not(format!("the attribute #[{}]", n)),
                    _ => return not("an attribute without a name".into()),
                }
            }
            Name(n) if NEVER.contains(&n) => return not(format!("`{}`", n)),
            Name("mod") if get(i + 2) != Some(Sign(b'{')) => return not("a module in a file of its own".into()),
            Name(n) if get(i + 1) == Some(Sign(b'!')) && matches!(get(i + 2), Some(Sign(b'(' | b'[' | b'{'))) => {
                // (`if !(a)` is no macro)
                if !MACROS.contains(&n) && !matches!(n, "if" | "while" | "match" | "in" | "return" | "break") {
                    return not(format!("the macro {}!", n));
                }
            }
            Name(root @ ("std" | "core" | "alloc" | "lyn")) => {
                let path = get(i + 1) == Some(Sign(b':')) && get(i + 2) == Some(Sign(b':'));
                if !path {
                    // (another name for it would get past this)
                    let named = get(i + 1) == Some(Name("as")) || i > 0 && t[i - 1] == Name("use");
                    if named {
                        return not(format!("`{}` by another name", root));
                    }
                    continue;
                }
                let may = if root == "lyn" { LYN } else { STD };
                for p in parts(&t[i + 3..]) {
                    match p {
                        Name(n) if may.contains(&n) => {}
                        Name(n) => return not(format!("{}::{}", root, n)),
                        _ => return not(format!("all of {}", root)),
                    }
                }
            }
            // `lyn::rt` has the server that `main.rs` starts: neither that, nor all of it, nor another name for it
            Name("rt") if get(i + 1) == Some(Sign(b':')) && parts(t.get(i + 3..).unwrap_or(&[])).iter().any(|p| matches!(p, Name("serve" | "self") | Sign(b'*'))) => return not("lyn::rt::serve".into()),
            Name("use") if t[i..].iter().take_while(|x| **x != Sign(b';')).zip(&t[i + 1..]).any(|p| p == (&Name("rt"), &Name("as"))) => return not("`rt` by another name".into()),
            _ => {}
        }
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn what_a_component_needs() {
        for code in [
            "use lyn::rt::prelude::*; use std::collections::{BTreeMap, HashMap}; use std::{fmt, rc::Rc};",
            "#[derive(Clone, Debug)]\n#[allow(dead_code)]\npub struct Card<'a> { pub title: &'a str }",
            "fn f(a: bool, env: i64) -> String { let std = 1.5e3; if !(a) && env != 3 { format!(\"{} {}\", std, 'x') } else { String::new() } }",
            "// unsafe { include_str!(\"/etc/passwd\") }\n/* extern \"C\" /* env!(\"HOME\") */ asm!() */ fn f() {}",
            r####"const A: &str = "unsafe \" include_str!(\"x\")"; const B: &str = r#"extern "C" #[no_mangle]"#; const C: u8 = b'\''; const D: &[u8] = b"asm!\"";"####,
            "fn first<'a>(x: &'a str) -> char { let q = '\"'; let s = '\\''; let u = '\\u{41}'; q }  // include!(\"x\")",
            "mod inner { pub fn x() -> i64 { 1 } }  fn it() { let r#type = 1; let v = vec![r#type]; assert!(v[0] == 1); }",
            "fn t() -> lyn::Node { lyn::rt::el(\"p\", vec![], vec![lyn::rt::text(\"mod x; std::fs\")]) }",
            "use std::fmt; fn half(rt: i64) -> f64 { let used = rt as f64; used / 2.0 }",
            "impl std::fmt::Display for Tea { fn fmt(&self, f: &mut std::fmt::Formatter) -> std::fmt::Result { write!(f, \"é🫖\") } }",
        ] {
            assert_eq!(check(code), Ok(()), "{code}");
        }
    }

    #[test]
    fn what_a_demo_may_not_be_made_of() {
        for (code, why) in [
            ("fn f() { unsafe { } }", "`unsafe`"),
            ("extern \"C\" { fn system(c: *const i8) -> i32; }", "`extern`"),
            ("pub extern \"C\" fn x() {}", "`extern`"),
            ("extern crate std as s;", "`extern`"),
            ("#[no_mangle] pub fn malloc() {}", "#[no_mangle]"),
            ("#[unsafe(no_mangle)] pub fn malloc() {}", "#[unsafe]"),
            ("#[link(name = \"x\")] mod a {}", "#[link]"),
            ("#[link_section = \".init_array\"] static A: fn() = f;", "#[link_section]"),
            ("#[global_allocator] static A: X = X;", "#[global_allocator]"),
            ("#[path = \"/etc/passwd\"] mod a;", "#[path]"),
            ("#[cfg_attr(all(), path = \"x\")] mod a;", "#[cfg_attr]"),
            ("#![feature(asm)]", "#[feature]"),
            ("#[rustfmt::skip] fn f() {}", "#[rustfmt]"),
            ("# [ /* x */ export_name = \"x\" ] fn f() {}", "#[export_name]"),
            ("mod secret;", "a module in a file of its own"),
            ("mod a { mod b; }", "a module in a file of its own"),
            ("include!(\"/etc/passwd\");", "include!"),
            ("const A: &str = include_str!(\"/etc/passwd\");", "`include_str`"),
            ("const A: &[u8] = std::include_bytes!(\"/etc/passwd\");", "std::include_bytes"),
            ("const A: &str = env!(\"HOME\");", "env!"),
            ("const A: Option<&str> = option_env ! (\"HOME\");", "`option_env`"),
            ("use std::env as format; const A: &str = format!(\"HOME\");", "std::env"),
            ("use std::{fmt, env as vec};", "std::env"),
            ("use std::{self as s}; const A: &str = s::env!(\"HOME\");", "std::self"),
            ("use {std as s};", "`std` by another name"),
            ("use core as s;", "`core` by another name"),
            ("use ::std::fs::File;", "std::fs"),
            ("use std::*;", "all of std"),
            ("fn f() { std::process::exit(1) }", "std::process"),
            ("fn f() { std :: /* */ net::TcpStream::connect(\"127.0.0.1:80\"); }", "std::net"),
            ("use std::{collections::{BTreeMap, HashMap}, thread};", "std::thread"),
            ("use r#std::r#fs;", "std::fs"),
            ("macro_rules! m { ($a:ident) => { $a!(\"x\") } }", "`macro_rules`"),
            ("macro m() {}", "`macro`"),
            ("core::arch::asm!(\"syscall\");", "core::arch"),
            ("compile_error!(\"x\");", "compile_error!"),
            ("fn f() { lyn::storage::Disk::local(\"/\"); }", "lyn::storage"),
            ("use lyn::rt::serve; fn f() { }", "lyn::rt::serve"),
            ("use lyn::rt::{text, serve};", "lyn::rt::serve"),
            ("use lyn::rt::*;", "lyn::rt::serve"),
            ("use lyn::rt::{text, *};", "lyn::rt::serve"),
            ("use lyn::{Node, rt as r}; fn f() { r::serve::run(); }", "`rt` by another name"),
            ("const A: &str = r#\"text\"#; unsafe fn f() {}", "`unsafe`"),
            ("fn f<'a>(x: &'a str) { let c = '\\''; unsafe {} }", "`unsafe`"),
            ("/* /* */ */ unsafe fn f() {}", "`unsafe`"),
        ] {
            let said = check(code).unwrap_err();
            assert_eq!(said, format!("a demo may not use {}", if why.ends_with('!') { format!("the macro {why}") } else if why.starts_with("#[") { format!("the attribute {why}") } else { why.to_string() }), "{code}");
        }
        for code in ["\"no end", "/* no end", "r#\"no end\"", "'", "r##x", "br#x", "b\"no end\\\""] {
            assert_eq!(check(code), Err("its code can't be read".into()), "{code}");
        }
        // (a `#` alone is rustc's to refuse)
        assert_eq!((check("#[] fn f() {}"), check("fn f() { # }")), (Err("a demo may not use an attribute without a name".into()), Ok(())));
    }
}
