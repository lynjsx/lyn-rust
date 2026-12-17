//! What the compiler knows about types: enough to write the JavaScript that means the same (`7 / 2` of two integers is
//! 3). A type it doesn't know is `Unknown`, and code whose meaning depends on it is an error.

use std::collections::HashMap;

#[derive(Debug, Clone, PartialEq)]
pub enum Ty {
    /// Whether it is unsigned, and its bits when they are fewer than 64
    Int(bool, u8),
    Float,
    Bool,
    Str,
    Char,
    Unit,
    Opt(Box<Ty>),
    List(Box<Ty>),
    Iter(Box<Ty>),
    Tuple(Vec<Ty>),
    Map(Box<Ty>),
    Struct(String),
    Enum(String),
    Result(Box<Ty>),
    Json,
    Node,
    /// The event of a handler, and what comes from it
    Event,
    Unknown,
}

pub const INT: Ty = Ty::Int(false, 64);

impl Ty {
    pub fn is_num(&self) -> bool {
        matches!(self, Ty::Int(..) | Ty::Float)
    }

    /// Values JavaScript compares with `===`.
    pub fn plain(&self) -> bool {
        matches!(self, Ty::Int(..) | Ty::Float | Ty::Bool | Ty::Str | Ty::Char | Ty::Enum(_))
    }

    /// What iterating over it gives.
    pub fn item(&self) -> Ty {
        match self {
            Ty::List(t) | Ty::Iter(t) | Ty::Opt(t) => (**t).clone(),
            _ => Ty::Unknown,
        }
    }
}

#[derive(Debug, Clone, Default)]
pub struct Types {
    /// Each struct's fields, in order
    pub structs: HashMap<String, Vec<(String, String)>>,
    /// Each enum's variants, when none has data
    pub enums: HashMap<String, Vec<String>>,
    pub aliases: HashMap<String, String>,
    /// The type of each `const` and `static`
    pub consts: HashMap<String, String>,
    /// The type each function of the project returns
    pub fns: HashMap<String, String>,
}

/// `a, b<c, d>` as `["a", "b<c, d>"]`
pub fn split_commas(s: &str) -> Vec<&str> {
    let b = s.as_bytes();
    let (mut depth, mut start, mut out) = (0i32, 0, Vec::new());
    for i in 0..b.len() {
        match b[i] {
            b'<' | b'(' | b'[' | b'{' => depth += 1,
            b'>' if i > 0 && b[i - 1] == b'-' => {}
            b'>' | b')' | b']' | b'}' => depth -= 1,
            b',' if depth == 0 => {
                out.push(s[start..i].trim());
                start = i + 1;
            }
            _ => {}
        }
    }
    if !s[start..].trim().is_empty() {
        out.push(s[start..].trim());
    }
    out
}

/// `Vec<Row>` as `("Vec", ["Row"])`; the name is the last of a path.
pub fn generic(t: &str) -> (&str, Vec<&str>) {
    let (head, args) = match t.find('<') {
        Some(i) if t.ends_with('>') => (&t[..i], split_commas(&t[i + 1..t.len() - 1])),
        _ => (t, vec![]),
    };
    (head.trim().rsplit("::").next().unwrap_or(head).trim(), args)
}

/// `&'a mut T` as `T`
pub fn strip_ref(t: &str) -> &str {
    let mut t = t.trim();
    while let Some(r) = t.strip_prefix('&') {
        t = r.trim_start();
        if t.starts_with('\'') {
            t = t[1..].trim_start_matches(|c: char| c.is_alphanumeric() || c == '_').trim_start();
        }
        if let Some(r) = t.strip_prefix("mut ") {
            t = r.trim_start();
        }
    }
    t
}

impl Types {
    pub fn parse(&self, text: &str) -> Ty {
        self.parse_depth(text, 0)
    }

    fn parse_depth(&self, text: &str, depth: usize) -> Ty {
        if depth > 12 {
            return Ty::Unknown;
        }
        let t = strip_ref(text);
        let sub = |s: &str| Box::new(self.parse_depth(s, depth + 1));
        if let Some(inner) = t.strip_prefix('[').and_then(|s| s.strip_suffix(']')) {
            return Ty::List(sub(inner.split(';').next().unwrap_or(inner)));
        }
        if let Some(inner) = t.strip_prefix('(').and_then(|s| s.strip_suffix(')')) {
            let parts = split_commas(inner);
            return if parts.is_empty() { Ty::Unit } else { Ty::Tuple(parts.iter().map(|p| *sub(p)).collect()) };
        }
        let (name, args) = generic(t);
        let first = || args.first().map_or(Box::new(Ty::Unknown), |a| sub(a));
        match name {
            "i64" | "i128" | "isize" => INT,
            "u64" | "u128" | "usize" => Ty::Int(true, 64),
            "i32" => Ty::Int(false, 32),
            "u32" => Ty::Int(true, 32),
            "i16" => Ty::Int(false, 16),
            "u16" => Ty::Int(true, 16),
            "i8" => Ty::Int(false, 8),
            "u8" => Ty::Int(true, 8),
            "f64" | "f32" => Ty::Float,
            "bool" => Ty::Bool,
            "str" | "String" | "Cow" => Ty::Str,
            "char" => Ty::Char,
            "Option" => Ty::Opt(first()),
            "Vec" | "VecDeque" | "BTreeSet" | "HashSet" => Ty::List(first()),
            "Box" | "Rc" | "Arc" => *first(),
            "HashMap" | "BTreeMap" => Ty::Map(args.get(1).map_or(Box::new(Ty::Unknown), |a| sub(a))),
            "Result" => Ty::Result(first()),
            "Json" => Ty::Json,
            "Node" => Ty::Node,
            "Event" => Ty::Event,
            _ if self.structs.contains_key(name) => Ty::Struct(name.into()),
            _ if self.enums.contains_key(name) => Ty::Enum(name.into()),
            _ => match self.aliases.get(name) {
                Some(a) => self.parse_depth(a, depth + 1),
                None => Ty::Unknown,
            },
        }
    }

    pub fn field(&self, of: &Ty, name: &str) -> Ty {
        match of {
            Ty::Struct(s) => match self.structs[s].iter().find(|(n, _)| n == name) {
                Some((_, t)) => self.parse(t),
                None => Ty::Unknown,
            },
            Ty::Tuple(ts) => name.parse::<usize>().ok().and_then(|i| ts.get(i).cloned()).unwrap_or(Ty::Unknown),
            Ty::Event => match name {
                "value" | "key" | "name" | "type" | "id" | "code" => Ty::Str,
                "checked" | "shiftKey" | "ctrlKey" | "metaKey" | "altKey" => Ty::Bool,
                _ => Ty::Event,
            },
            _ => Ty::Unknown,
        }
    }

    /// Whether values of a type can be sent as JSON and read back: what `lyn::rt::ToJson` and `FromJson` are for.
    pub fn sendable(&self, text: &str, open: &mut Vec<String>) -> bool {
        let t = text.trim();
        if t.starts_with('&') {
            return false; // (a struct with lifetimes: written by hand)
        }
        if let Some(inner) = t.strip_prefix('[').and_then(|s| s.strip_suffix(']')) {
            let _ = inner;
            return false;
        }
        if let Some(inner) = t.strip_prefix('(').and_then(|s| s.strip_suffix(')')) {
            let parts = split_commas(inner);
            return (2..=3).contains(&parts.len()) && parts.iter().all(|p| self.sendable(p, open));
        }
        let (name, args) = generic(t);
        match name {
            "i8" | "i16" | "i32" | "i64" | "isize" | "u8" | "u16" | "u32" | "u64" | "usize" | "f64" | "f32" | "bool"
            | "String" | "char" | "Json" => true,
            "Option" | "Vec" | "Box" => args.len() == 1 && self.sendable(args[0], open),
            "HashMap" | "BTreeMap" => args.len() == 2 && args[0] == "String" && self.sendable(args[1], open),
            _ if self.enums.contains_key(name) => true,
            _ if open.iter().any(|o| o == name) => true,
            _ => match self.structs.get(name) {
                Some(fields) if args.is_empty() => {
                    open.push(name.to_string());
                    let ok = fields.iter().all(|(_, t)| self.sendable(t, open));
                    open.pop();
                    ok
                }
                _ => match self.aliases.get(name) {
                    Some(a) => self.sendable(&a.clone(), open),
                    None => false,
                },
            },
        }
    }
}
