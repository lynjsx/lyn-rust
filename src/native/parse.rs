//! Reads the body of a component: Rust statements and expressions with markup in them.
//!
//! It knows the Rust that is written in function bodies. What it can't read is an error at its place: code must never
//! be passed over, as the server and the browser would then do different things.

use super::ast::*;
use crate::core::VOID_ELEMENTS;

#[derive(Debug, Clone)]
pub struct SyntaxError {
    pub at: usize,
    pub message: String,
}

type Res<T> = Result<T, SyntaxError>;

pub struct Parser<'a> {
    pub src: &'a str,
    b: &'a [u8],
    pub pos: usize,
    next_id: u32,
    /// `if x == Foo {`: the `{` is the branch, not a `Foo { ... }`
    no_struct: bool,
    /// In a guard of a match arm: the `=>` is the arm's
    no_arrow: bool,
    depth: usize,
    /// Where a guard is among the statements: it would guard nothing there
    pub inside: Vec<usize>,
}

pub fn is_ident_byte(b: u8) -> bool {
    b.is_ascii_alphanumeric() || b == b'_' || b >= 0x80
}

/// The position after spaces and comments.
pub fn skip_trivia(b: &[u8], mut i: usize) -> usize {
    loop {
        while i < b.len() && b[i].is_ascii_whitespace() {
            i += 1;
        }
        if b[i.min(b.len())..].starts_with(b"//") {
            while i < b.len() && b[i] != b'\n' {
                i += 1;
            }
        } else if b[i.min(b.len())..].starts_with(b"/*") {
            let mut depth = 0;
            while i < b.len() {
                if b[i..].starts_with(b"/*") {
                    depth += 1;
                    i += 2;
                } else if b[i..].starts_with(b"*/") {
                    depth -= 1;
                    i += 2;
                    if depth == 0 {
                        break;
                    }
                } else {
                    i += 1;
                }
            }
        } else {
            return i;
        }
    }
}

/// The end of the string, character or lifetime that starts at `i`, if one does.
pub fn skip_literal(b: &[u8], i: usize) -> Option<usize> {
    let mut p = i;
    if matches!(b[p], b'b' | b'c') && p + 1 < b.len() && matches!(b[p + 1], b'"' | b'r' | b'\'') {
        p += 1;
    }
    if b[p] == b'r' && p + 1 < b.len() && matches!(b[p + 1], b'"' | b'#') {
        let mut hashes = 0;
        let mut q = p + 1;
        while q < b.len() && b[q] == b'#' {
            hashes += 1;
            q += 1;
        }
        if q >= b.len() || b[q] != b'"' {
            return None; // r#type
        }
        q += 1;
        while q < b.len() {
            if b[q] == b'"' && b[q + 1..].len() >= hashes && b[q + 1..q + 1 + hashes].iter().all(|c| *c == b'#') {
                return Some(q + 1 + hashes);
            }
            q += 1;
        }
        return Some(b.len());
    }
    if b[p] == b'"' {
        let mut q = p + 1;
        while q < b.len() && b[q] != b'"' {
            q += if b[q] == b'\\' { 2 } else { 1 };
        }
        return Some((q + 1).min(b.len()));
    }
    if b[p] == b'\'' {
        if p + 1 < b.len() && b[p + 1] == b'\\' {
            let mut q = p + 3;
            while q < b.len() && b[q] != b'\'' {
                q += 1;
            }
            return Some((q + 1).min(b.len()));
        }
        // 'x' or 'lifetime
        let mut q = p + 1;
        if q < b.len() {
            q += 1;
            while q < b.len() && (b[q] & 0xC0) == 0x80 {
                q += 1;
            }
        }
        if q < b.len() && b[q] == b'\'' {
            return Some(q + 1);
        }
        let mut q = p + 1;
        while q < b.len() && is_ident_byte(b[q]) {
            q += 1;
        }
        return Some(q);
    }
    None
}

/// The position after the bracket that closes the one at `i`.
pub fn skip_balanced(b: &[u8], i: usize) -> usize {
    let mut depth = 0usize;
    let mut p = i;
    while p < b.len() {
        let t = skip_trivia(b, p);
        if t != p {
            p = t;
            continue;
        }
        let start_of_word = p == 0 || !is_ident_byte(b[p - 1]);
        if matches!(b[p], b'"' | b'\'') || (start_of_word && matches!(b[p], b'r' | b'b' | b'c')) {
            if let Some(e) = skip_literal(b, p) {
                p = e;
                continue;
            }
        }
        match b[p] {
            b'(' | b'[' | b'{' => depth += 1,
            b')' | b']' | b'}' => {
                depth = depth.saturating_sub(1);
                if depth == 0 {
                    return p + 1;
                }
            }
            _ => {}
        }
        p += 1;
    }
    b.len()
}

const BINARY: &[(&str, u8)] = &[
    ("||", 1),
    ("&&", 2),
    ("==", 3),
    ("!=", 3),
    ("<=", 3),
    (">=", 3),
    ("<<", 7),
    (">>", 7),
    ("<", 3),
    (">", 3),
    ("|", 4),
    ("^", 5),
    ("&", 6),
    ("+", 8),
    ("-", 8),
    ("*", 9),
    ("/", 9),
    ("%", 9),
];

const ASSIGN: &[&str] = &["<<=", ">>=", "+=", "-=", "*=", "/=", "%=", "&=", "|=", "^="];

const KEYWORDS: &[&str] = &[
    "as", "break", "const", "continue", "crate", "dyn", "else", "enum", "extern", "fn", "for", "if", "impl", "in",
    "let", "loop", "match", "mod", "move", "mut", "pub", "ref", "return", "static", "struct", "super", "trait", "type",
    "unsafe", "use", "where", "while", "async", "await",
];

impl<'a> Parser<'a> {
    pub fn new(src: &'a str, pos: usize, first_id: u32) -> Self {
        Self { src, b: src.as_bytes(), pos, next_id: first_id, no_struct: false, no_arrow: false, depth: 0, inside: Vec::new() }
    }

    pub fn last_id(&self) -> u32 {
        self.next_id
    }

    fn fail<T>(&self, message: impl Into<String>) -> Res<T> {
        self.fail_at(self.pos, message)
    }

    fn fail_at<T>(&self, at: usize, message: impl Into<String>) -> Res<T> {
        Err(SyntaxError { at: at.min(self.src.len()), message: message.into() })
    }

    fn trivia(&mut self) {
        self.pos = skip_trivia(self.b, self.pos);
    }

    fn at(&self, s: &str) -> bool {
        self.b[self.pos..].starts_with(s.as_bytes())
    }

    fn peek(&self) -> u8 {
        *self.b.get(self.pos).unwrap_or(&0)
    }

    fn peek_word(&self) -> &'a str {
        let mut e = self.pos;
        if e < self.b.len() && self.b[e].is_ascii_digit() {
            return "";
        }
        while e < self.b.len() && is_ident_byte(self.b[e]) {
            e += 1;
        }
        &self.src[self.pos..e]
    }

    fn word(&mut self, w: &str) -> bool {
        self.trivia();
        if self.peek_word() == w {
            self.pos += w.len();
            return true;
        }
        false
    }

    fn eat(&mut self, s: &str) -> bool {
        self.trivia();
        if self.at(s) {
            self.pos += s.len();
            return true;
        }
        false
    }

    fn expect(&mut self, s: &str) -> Res<()> {
        if self.eat(s) {
            return Ok(());
        }
        let found = self.src[self.pos..].chars().next().map_or("the end of the file".into(), |c| format!("`{}`", c));
        self.fail(format!("expected `{}`, found {}", s, found))
    }

    fn ident(&mut self) -> Res<String> {
        self.trivia();
        if self.at("r#") {
            self.pos += 2;
        }
        let w = self.peek_word();
        if w.is_empty() {
            return self.fail("expected a name");
        }
        self.pos += w.len();
        Ok(w.to_string())
    }

    fn mk(&mut self, start: usize, kind: Kind) -> Expr {
        self.next_id += 1;
        Expr { id: self.next_id, span: Span { start, end: self.pos }, kind }
    }

    // --- statements ---------------------------------------------------------------------------------------------------

    /// `{ ... }`
    pub fn block(&mut self) -> Res<Block> {
        self.trivia();
        let start = self.pos;
        self.expect("{")?;
        let (ns, na) = (std::mem::take(&mut self.no_struct), std::mem::take(&mut self.no_arrow));
        let mut stmts = Vec::new();
        loop {
            let from = self.pos;
            self.trivia();
            self.inside.extend(crate::compiler::directives::marked_lines(self.src, from, self.pos));
            if self.eat("}") {
                break;
            }
            if self.pos >= self.b.len() {
                return self.fail_at(start, "this `{` is never closed");
            }
            if self.eat(";") {
                continue;
            }
            stmts.push(self.stmt()?);
        }
        self.no_struct = ns;
        self.no_arrow = na;
        Ok(Block { span: Span { start, end: self.pos }, stmts })
    }

    fn stmt(&mut self) -> Res<Stmt> {
        let start = self.pos;
        while self.at("#[") {
            let from = self.pos;
            self.pos = skip_balanced(self.b, self.pos + 1);
            if crate::compiler::directives::is_lyn_guard(&self.src[from..self.pos]) {
                self.inside.push(from);
            }
            self.trivia();
        }
        let w = self.peek_word();
        if w == "let" {
            self.pos += 3;
            let pat = self.pattern()?;
            let ty = if self.eat(":") { Some(self.type_text()?) } else { None };
            let value = if self.eat("=") { Some(self.expr()?) } else { None };
            let other = if self.word("else") { Some(self.block()?) } else { None };
            self.expect(";")?;
            return Ok(Stmt { span: Span { start, end: self.pos }, kind: StmtKind::Let(pat, ty, value, other) });
        }
        let item = matches!(w, "fn" | "struct" | "enum" | "use" | "const" | "static" | "type" | "impl" | "trait" | "mod")
            || (w == "unsafe" && self.src[self.pos + 6..].trim_start().starts_with("fn"))
            || (w == "async" && self.src[self.pos + 5..].trim_start().starts_with("fn"));
        if item {
            let mut names = Vec::new();
            loop {
                self.trivia();
                match self.peek() {
                    0 => return self.fail_at(start, "this item never ends"),
                    b';' => {
                        self.pos += 1;
                        break;
                    }
                    b'{' if w != "use" => {
                        collect_names(self.src, self.pos, skip_balanced(self.b, self.pos), &mut names);
                        self.pos = skip_balanced(self.b, self.pos);
                        if !matches!(w, "const" | "static") {
                            break;
                        }
                    }
                    b'(' | b'[' | b'{' => self.pos = skip_balanced(self.b, self.pos),
                    _ => {
                        self.pos = match skip_literal(self.b, self.pos) {
                            Some(e) if !is_ident_byte(self.peek()) || e > self.pos + 1 => e,
                            _ => self.pos + self.src[self.pos..].chars().next().map_or(1, char::len_utf8),
                        }
                    }
                }
            }
            return Ok(Stmt { span: Span { start, end: self.pos }, kind: StmtKind::Item(names) });
        }
        let e = match w {
            "if" | "match" | "while" | "for" | "loop" => {
                let e = self.primary()?;
                self.trivia();
                // (as a statement it ends with its `}`, unless it is the receiver of something)
                if self.peek() == b'.' && !self.at("..") || self.peek() == b'?' {
                    self.after(e)?
                } else {
                    let semi = self.eat(";");
                    return Ok(Stmt { span: Span { start, end: self.pos }, kind: StmtKind::Expr(e, semi) });
                }
            }
            _ if self.peek() == b'{' && !self.object_ahead() => {
                let b = self.block()?;
                let e = self.mk(start, Kind::Block(b));
                let semi = self.eat(";");
                return Ok(Stmt { span: Span { start, end: self.pos }, kind: StmtKind::Expr(e, semi) });
            }
            _ => self.expr()?,
        };
        self.trivia();
        let semi = self.eat(";");
        if !semi && self.peek() != b'}' {
            return self.fail("expected `;` or `}`");
        }
        Ok(Stmt { span: Span { start, end: self.pos }, kind: StmtKind::Expr(e, semi) })
    }

    // --- types and patterns -------------------------------------------------------------------------------------------

    /// A type, as it is written.
    fn type_text(&mut self) -> Res<String> {
        self.trivia();
        let start = self.pos;
        let mut angle = 0usize;
        while self.pos < self.b.len() {
            match self.peek() {
                b'<' => {
                    angle += 1;
                    self.pos += 1
                }
                b'-' if self.at("->") => self.pos += 2,
                b'>' if angle > 0 => {
                    angle -= 1;
                    self.pos += 1
                }
                b'(' | b'[' => self.pos = skip_balanced(self.b, self.pos),
                b',' if angle > 0 => self.pos += 1,
                b'=' if angle > 0 => self.pos += 1,
                b',' | b'=' | b';' | b')' | b']' | b'}' | b'>' | b'|' | b'{' => break,
                _ => self.pos += 1,
            }
        }
        let t = self.src[start..self.pos].trim().to_string();
        if t.is_empty() {
            return self.fail("expected a type");
        }
        Ok(t)
    }

    /// The type after `as`.
    fn cast_type(&mut self) -> Res<String> {
        self.trivia();
        let start = self.pos;
        while self.eat("&") || self.eat("*") || self.word("const") || self.word("mut") {}
        loop {
            self.ident()?;
            if self.at("<") {
                let mut depth = 0;
                while self.pos < self.b.len() {
                    match self.peek() {
                        b'<' => depth += 1,
                        b'>' => depth -= 1,
                        _ => {}
                    }
                    self.pos += 1;
                    if depth == 0 {
                        break;
                    }
                }
            }
            if !self.at("::") {
                break;
            }
            self.pos += 2;
        }
        Ok(self.src[start..self.pos].trim().to_string())
    }

    pub fn pattern(&mut self) -> Res<Pat> {
        self.trivia();
        let start = self.pos;
        self.eat("|");
        let first = self.pattern_one()?;
        self.trivia();
        if self.peek() != b'|' || self.at("||") {
            return Ok(first);
        }
        let mut all = vec![first];
        loop {
            self.trivia();
            if self.peek() != b'|' || self.at("||") {
                break;
            }
            self.pos += 1;
            all.push(self.pattern_one()?);
        }
        Ok(Pat { span: Span { start, end: self.pos }, kind: PatKind::Or(all), ty: None })
    }

    fn patterns(&mut self, close: &str) -> Res<Vec<Pat>> {
        let mut out = Vec::new();
        while !self.eat(close) {
            out.push(self.pattern()?);
            if !self.eat(",") {
                self.expect(close)?;
                break;
            }
        }
        Ok(out)
    }

    fn pattern_one(&mut self) -> Res<Pat> {
        self.trivia();
        let start = self.pos;
        let done = |p: &Self, kind| Ok(Pat { span: Span { start, end: p.pos }, kind, ty: None });
        if self.eat("..=") {
            let hi = self.pattern_value()?;
            return done(self, PatKind::Range(None, Some(Box::new(hi)), true));
        }
        if self.eat("..") {
            return done(self, PatKind::Rest);
        }
        if self.eat("&") {
            self.word("mut");
            let p = self.pattern_one()?;
            return done(self, PatKind::Ref(Box::new(p)));
        }
        if self.eat("(") {
            let mut ps = Vec::new();
            let mut comma = false;
            while !self.eat(")") {
                ps.push(self.pattern()?);
                comma = self.eat(",");
                if !comma {
                    self.expect(")")?;
                    break;
                }
            }
            if ps.len() == 1 && !comma {
                return Ok(ps.remove(0));
            }
            return done(self, PatKind::Tuple(ps));
        }
        if self.eat("[") {
            let ps = self.patterns("]")?;
            return done(self, PatKind::Slice(ps));
        }
        let c = self.peek();
        if c.is_ascii_digit() || matches!(c, b'-' | b'"' | b'\'') || self.at("r\"") || self.at("r#\"") {
            let lo = self.pattern_value()?;
            return self.pattern_range(start, lo);
        }
        let w = self.peek_word();
        if w == "true" || w == "false" {
            self.pos += w.len();
            let e = self.mk(start, Kind::Bool(w == "true"));
            return done(self, PatKind::Lit(Box::new(e)));
        }
        if w == "_" {
            self.pos += 1;
            return done(self, PatKind::Wild);
        }
        self.word("ref");
        let is_mut = self.word("mut");
        let mut path = vec![self.ident()?];
        while self.at("::") {
            self.pos += 2;
            path.push(self.ident()?);
        }
        self.trivia();
        if self.peek() == b'(' {
            self.pos += 1;
            let ps = self.patterns(")")?;
            return done(self, PatKind::TupleStruct(path, ps));
        }
        if self.peek() == b'{' && !is_mut && path.last().is_some_and(|n| n.starts_with(|c: char| c.is_uppercase())) {
            self.pos += 1;
            let mut fields = Vec::new();
            while !self.eat("}") {
                if self.eat("..") {
                    self.expect("}")?;
                    break;
                }
                let fstart = self.pos;
                self.word("ref");
                let m = self.word("mut");
                let name = self.ident()?;
                let p = if self.eat(":") {
                    self.pattern()?
                } else {
                    Pat { span: Span { start: fstart, end: self.pos }, kind: PatKind::Bind(name.clone(), m, None), ty: None }
                };
                fields.push((name, p));
                if !self.eat(",") {
                    self.expect("}")?;
                    break;
                }
            }
            return done(self, PatKind::Struct(path, fields));
        }
        if self.at("..=") || (self.at("..") && path.len() > 1) {
            let e = self.mk(start, Kind::Path(path));
            return self.pattern_range(start, e);
        }
        let constant = path.len() > 1
            || path[0] == "None"
            || (path[0].len() > 1 && path[0].starts_with(|c: char| c.is_ascii_uppercase()));
        if constant && !is_mut {
            return done(self, PatKind::Path(path));
        }
        let sub = if self.eat("@") { Some(Box::new(self.pattern_one()?)) } else { None };
        done(self, PatKind::Bind(path.remove(0), is_mut, sub))
    }

    fn pattern_range(&mut self, start: usize, lo: Expr) -> Res<Pat> {
        let incl = self.at("..=");
        if !self.at("..") {
            return Ok(Pat { span: Span { start, end: self.pos }, kind: PatKind::Lit(Box::new(lo)), ty: None });
        }
        self.pos += if incl { 3 } else { 2 };
        let c = self.peek();
        let hi = if c.is_ascii_digit() || matches!(c, b'-' | b'\'') || (is_ident_byte(c) && self.peek_word() != "if") {
            Some(Box::new(self.pattern_value()?))
        } else {
            None
        };
        Ok(Pat { span: Span { start, end: self.pos }, kind: PatKind::Range(Some(Box::new(lo)), hi, incl), ty: None })
    }

    fn pattern_value(&mut self) -> Res<Expr> {
        self.trivia();
        let start = self.pos;
        if self.eat("-") {
            let e = self.primary()?;
            return Ok(self.mk(start, Kind::Unary("-", Box::new(e))));
        }
        let ns = std::mem::replace(&mut self.no_struct, true);
        let e = self.primary();
        self.no_struct = ns;
        e
    }

    // --- expressions --------------------------------------------------------------------------------------------------

    pub fn expr(&mut self) -> Res<Expr> {
        self.depth += 1;
        if self.depth > 120 {
            return self.fail("this is nested too deeply");
        }
        let e = self.assignment();
        self.depth -= 1;
        e
    }

    /// Inside `( )`, `[ ]` or `{ }`: `Foo { ... }` and `x => y` are themselves again.
    fn inner<T>(&mut self, f: impl FnOnce(&mut Self) -> Res<T>) -> Res<T> {
        let (ns, na) = (std::mem::take(&mut self.no_struct), std::mem::take(&mut self.no_arrow));
        let r = f(self);
        self.no_struct = ns;
        self.no_arrow = na;
        r
    }

    fn assignment(&mut self) -> Res<Expr> {
        self.trivia();
        let start = self.pos;
        let lhs = self.ternary()?;
        self.trivia();
        for op in ASSIGN {
            if self.at(op) {
                self.pos += op.len();
                let rhs = self.expr()?;
                return Ok(self.mk(start, Kind::Assign(op, Box::new(lhs), Box::new(rhs))));
            }
        }
        if self.peek() == b'=' && !self.at("==") && !self.at("=>") {
            self.pos += 1;
            let rhs = self.expr()?;
            return Ok(self.mk(start, Kind::Assign("=", Box::new(lhs), Box::new(rhs))));
        }
        Ok(lhs)
    }

    fn ternary(&mut self) -> Res<Expr> {
        self.trivia();
        let start = self.pos;
        let cond = self.range()?;
        self.trivia();
        if self.peek() != b'?' {
            return Ok(cond);
        }
        self.pos += 1;
        let yes = self.expr()?;
        self.expect(":")?;
        let no = self.expr()?;
        Ok(self.mk(start, Kind::Ternary(Box::new(cond), Box::new(yes), Box::new(no))))
    }

    fn range(&mut self) -> Res<Expr> {
        self.trivia();
        let start = self.pos;
        let lo = if self.at("..") { None } else { Some(Box::new(self.binary(0)?)) };
        self.trivia();
        if !self.at("..") {
            return Ok(*lo.unwrap());
        }
        let incl = self.at("..=");
        self.pos += if incl { 3 } else { 2 };
        self.trivia();
        let ends = matches!(self.peek(), b')' | b']' | b'}' | b',' | b';' | 0) || (self.no_struct && self.peek() == b'{');
        let hi = if ends { None } else { Some(Box::new(self.binary(0)?)) };
        Ok(self.mk(start, Kind::Range(lo, hi, incl)))
    }

    fn binary(&mut self, min: u8) -> Res<Expr> {
        self.trivia();
        let start = self.pos;
        let mut lhs = self.unary()?;
        loop {
            self.trivia();
            if self.word("as") {
                let ty = self.cast_type()?;
                lhs = self.mk(start, Kind::Cast(Box::new(lhs), ty));
                continue;
            }
            if ASSIGN.iter().any(|op| self.at(op)) || self.at("=>") {
                return Ok(lhs);
            }
            let Some((op, prec)) = BINARY.iter().find(|(op, _)| self.at(op)) else { return Ok(lhs) };
            if *prec <= min {
                return Ok(lhs);
            }
            self.pos += op.len();
            let rhs = self.binary(*prec)?;
            lhs = self.mk(start, Kind::Binary(op, Box::new(lhs), Box::new(rhs)));
        }
    }

    fn unary(&mut self) -> Res<Expr> {
        self.trivia();
        let start = self.pos;
        for op in ["-", "!", "*"] {
            if self.at(op) {
                self.pos += 1;
                let e = self.unary()?;
                return Ok(self.mk(start, Kind::Unary(op, Box::new(e))));
            }
        }
        if self.at("&") {
            self.pos += 1; // (`&&x` is two of them)
            let m = self.word("mut");
            let e = self.unary()?;
            return Ok(self.mk(start, Kind::Ref(m, Box::new(e))));
        }
        let e = self.primary()?;
        self.after(e)
    }

    /// What follows an expression: `.field`, `.method()`, `(args)`, `[index]`, `?`.
    fn after(&mut self, mut e: Expr) -> Res<Expr> {
        let start = e.span.start;
        loop {
            self.trivia();
            match self.peek() {
                b'.' if !self.at("..") => {
                    self.pos += 1;
                    self.trivia();
                    if self.peek().is_ascii_digit() {
                        let s = self.pos;
                        while self.peek().is_ascii_digit() {
                            self.pos += 1;
                        }
                        let n = self.src[s..self.pos].to_string();
                        e = self.mk(start, Kind::Field(Box::new(e), n));
                        continue;
                    }
                    let name = self.ident()?;
                    if name == "await" {
                        return self.fail_at(start, "components are not async: call the function without `.await`");
                    }
                    let mut types = None;
                    if self.at("::<") {
                        self.pos += 3;
                        let s = self.pos;
                        let mut depth = 1;
                        while depth > 0 && self.pos < self.b.len() {
                            match self.peek() {
                                b'<' => depth += 1,
                                b'>' => depth -= 1,
                                _ => {}
                            }
                            self.pos += 1;
                        }
                        types = Some(self.src[s..self.pos - 1].trim().to_string());
                    }
                    if self.peek() == b'(' {
                        let args = self.args()?;
                        e = self.mk(start, Kind::Method(Box::new(e), name, types, args));
                    } else {
                        e = self.mk(start, Kind::Field(Box::new(e), name));
                    }
                }
                b'(' => {
                    let args = self.args()?;
                    e = self.mk(start, Kind::Call(Box::new(e), args));
                }
                b'[' => {
                    self.pos += 1;
                    let i = self.inner(|p| p.expr())?;
                    self.expect("]")?;
                    e = self.mk(start, Kind::Index(Box::new(e), Box::new(i)));
                }
                b'?' => {
                    // `x?` or `cond ? a : b`: after the operator comes no value
                    let next = skip_trivia(self.b, self.pos + 1);
                    let c = *self.b.get(next).unwrap_or(&0);
                    let value = is_ident_byte(c) && !self.src[next..].starts_with("as ")
                        || matches!(c, b'"' | b'\'' | b'(' | b'[' | b'{' | b'&' | b'!')
                            && !self.src[next..].starts_with("&&")
                            && !self.src[next..].starts_with("!=")
                        || c == b'<' && looks_like_jsx_start(self.src, next);
                    if value {
                        return Ok(e);
                    }
                    self.pos += 1;
                    e = self.mk(start, Kind::Try(Box::new(e)));
                }
                _ => return Ok(e),
            }
        }
    }

    fn args(&mut self) -> Res<Vec<Expr>> {
        self.expect("(")?;
        self.list(")")
    }

    fn list(&mut self, close: &str) -> Res<Vec<Expr>> {
        self.inner(|p| {
            let mut out = Vec::new();
            while !p.eat(close) {
                out.push(p.expr()?);
                if !p.eat(",") {
                    p.expect(close)?;
                    break;
                }
            }
            Ok(out)
        })
    }

    /// Whether `{` starts `{ "name": value }` rather than a block.
    fn object_ahead(&self) -> bool {
        let i = skip_trivia(self.b, self.pos + 1);
        if i < self.b.len() && self.b[i] == b'"' {
            if let Some(e) = skip_literal(self.b, i) {
                let e = skip_trivia(self.b, e);
                return e < self.b.len() && self.b[e] == b':' && !self.b[e..].starts_with(b"::");
            }
        }
        false
    }

    fn condition(&mut self) -> Res<Expr> {
        let ns = std::mem::replace(&mut self.no_struct, true);
        let c = self.expr();
        self.no_struct = ns;
        c
    }

    fn if_expr(&mut self, start: usize) -> Res<Expr> {
        let cond = self.condition()?;
        let then = self.block()?;
        let other = if self.word("else") {
            self.trivia();
            let s = self.pos;
            if self.word("if") {
                Some(Box::new(self.if_expr(s)?))
            } else {
                let b = self.block()?;
                Some(Box::new(self.mk(s, Kind::Block(b))))
            }
        } else {
            None
        };
        Ok(self.mk(start, Kind::If(Box::new(cond), then, other)))
    }

    fn closure_body(&mut self, start: usize, params: Vec<Pat>) -> Res<Expr> {
        if self.eat("->") {
            self.type_text()?;
        }
        let body = self.expr()?;
        Ok(self.mk(start, Kind::Closure(params, Box::new(body))))
    }

    fn primary(&mut self) -> Res<Expr> {
        self.trivia();
        let start = self.pos;
        let c = self.peek();
        if c == 0 {
            return self.fail("expected an expression");
        }
        if c == b'<' {
            if looks_like_jsx_start(self.src, self.pos) || self.at("<>") {
                let el = self.element()?;
                return Ok(self.mk(start, Kind::Jsx(Box::new(el))));
            }
            return self.fail("expected an expression, found `<`");
        }
        if c.is_ascii_digit() {
            return self.number();
        }
        if c == b'"' || self.at("r\"") || self.at("r#") && skip_literal(self.b, self.pos).is_some() {
            let end = skip_literal(self.b, self.pos).unwrap();
            let text = &self.src[start..end];
            self.pos = end;
            let value = match unquote(text) {
                Some(v) => v,
                None => return self.fail_at(start, "this string isn't one Rust can read"),
            };
            return Ok(self.mk(start, Kind::Str(value)));
        }
        if c == b'\'' {
            let end = skip_literal(self.b, self.pos).unwrap();
            let text = &self.src[start..end];
            if !text.ends_with('\'') || text.len() < 3 {
                if self.b.get(end) == Some(&b':') && is_ident_byte(self.b[start + 1]) {
                    return self.fail("a labeled loop or block isn't supported in a component: move it to a function of its own");
                }
                return self.fail("a string is written with double quotes: \"...\"");
            }
            let value = unquote(&format!("\"{}\"", text[1..text.len() - 1].replace('"', "\\\""))).unwrap_or_default();
            self.pos = end;
            let mut chars = value.chars();
            return match (chars.next(), chars.next()) {
                (Some(ch), None) => Ok(self.mk(start, Kind::Char(ch))),
                _ => self.fail_at(start, "a string is written with double quotes: \"...\""),
            };
        }
        if (self.at("b\"") || self.at("b'") || self.at("br\"") || self.at("c\"")) && skip_literal(self.b, self.pos).is_some() {
            self.pos = skip_literal(self.b, self.pos).unwrap();
            return Ok(self.mk(start, Kind::OtherMacro("b\"...\"".into(), vec![])));
        }
        match c {
            b'(' => {
                if !self.no_arrow {
                    let close = skip_balanced(self.b, self.pos);
                    if self.b[skip_trivia(self.b, close)..].starts_with(b"=>") {
                        self.pos += 1;
                        let params = self.patterns(")")?;
                        self.expect("=>")?;
                        return self.closure_body(start, params);
                    }
                }
                self.pos += 1;
                return self.inner(|p| {
                    if p.eat(")") {
                        return Ok(p.mk(start, Kind::Tuple(vec![])));
                    }
                    let e = p.expr()?;
                    if p.eat(",") {
                        let mut all = vec![e];
                        while !p.eat(")") {
                            all.push(p.expr()?);
                            if !p.eat(",") {
                                p.expect(")")?;
                                break;
                            }
                        }
                        return Ok(p.mk(start, Kind::Tuple(all)));
                    }
                    p.expect(")")?;
                    Ok(p.mk(start, Kind::Paren(Box::new(e))))
                });
            }
            b'[' => {
                self.pos += 1;
                return self.array(start, "]");
            }
            b'{' => {
                if self.object_ahead() {
                    self.pos += 1;
                    return self.inner(|p| {
                        let mut fields = Vec::new();
                        while !p.eat("}") {
                            p.trivia();
                            let s = p.pos;
                            let key = match p.primary()?.kind {
                                Kind::Str(k) => k,
                                _ => return p.fail_at(s, "expected \"name\": value"),
                            };
                            p.expect(":")?;
                            fields.push((key, p.expr()?));
                            if !p.eat(",") {
                                p.expect("}")?;
                                break;
                            }
                        }
                        Ok(p.mk(start, Kind::Object(fields)))
                    });
                }
                let b = self.block()?;
                return Ok(self.mk(start, Kind::Block(b)));
            }
            b'|' => {
                self.pos += 1;
                let mut params = Vec::new();
                if !self.eat("|") {
                    loop {
                        let mut p = self.pattern_one()?;
                        if self.eat(":") {
                            p.ty = Some(self.type_text()?.trim().to_string());
                        }
                        params.push(p);
                        if !self.eat(",") {
                            self.expect("|")?;
                            break;
                        }
                        if self.eat("|") {
                            break;
                        }
                    }
                }
                return self.closure_body(start, params);
            }
            _ => {}
        }
        let w = self.peek_word();
        if w.is_empty() {
            let c = self.src[self.pos..].chars().next().unwrap_or(' ');
            return self.fail(format!("expected an expression, found `{}`", c));
        }
        match w {
            "true" | "false" => {
                self.pos += w.len();
                return Ok(self.mk(start, Kind::Bool(w == "true")));
            }
            "if" => {
                self.pos += 2;
                return self.if_expr(start);
            }
            "let" => {
                self.pos += 3;
                let p = self.pattern()?;
                self.expect("=")?;
                let v = self.binary(2)?; // (up to the `&&` after it)
                return Ok(self.mk(start, Kind::Let(p, Box::new(v))));
            }
            "match" => {
                self.pos += 5;
                let subject = self.condition()?;
                self.expect("{")?;
                return self.inner(|p| {
                    let mut arms = Vec::new();
                    while !p.eat("}") {
                        let pat = p.pattern()?;
                        let guard = if p.word("if") {
                            p.no_arrow = true;
                            let g = p.expr()?;
                            p.no_arrow = false;
                            Some(g)
                        } else {
                            None
                        };
                        p.expect("=>")?;
                        p.trivia();
                        let s = p.pos;
                        let body = if p.peek() == b'{' && !p.object_ahead() {
                            let b = p.block()?;
                            let e = p.mk(s, Kind::Block(b));
                            p.after(e)?
                        } else {
                            p.expr()?
                        };
                        let block = matches!(body.kind, Kind::Block(_));
                        arms.push(Arm { pat, guard, body });
                        if !p.eat(",") && !block {
                            p.expect("}")?;
                            break;
                        }
                    }
                    Ok(p.mk(start, Kind::Match(Box::new(subject), arms)))
                });
            }
            "while" => {
                self.pos += 5;
                let c = self.condition()?;
                let b = self.block()?;
                return Ok(self.mk(start, Kind::While(Box::new(c), b)));
            }
            "loop" => {
                self.pos += 4;
                let b = self.block()?;
                return Ok(self.mk(start, Kind::Loop(b)));
            }
            "for" => {
                self.pos += 3;
                let p = self.pattern()?;
                if !self.word("in") {
                    return self.fail("expected `in`");
                }
                let e = self.condition()?;
                let b = self.block()?;
                return Ok(self.mk(start, Kind::For(p, Box::new(e), b)));
            }
            "move" => {
                self.pos += 4;
                let mut e = self.primary()?;
                e.span.start = start;
                return Ok(e);
            }
            "return" | "break" => {
                self.pos += w.len();
                self.trivia();
                let ends = matches!(self.peek(), b';' | b'}' | b',' | b')' | 0);
                let e = if ends { None } else { Some(Box::new(self.expr()?)) };
                return Ok(self.mk(start, if w == "return" { Kind::Return(e) } else { Kind::Break(e) }));
            }
            "continue" => {
                self.pos += w.len();
                return Ok(self.mk(start, Kind::Continue));
            }
            "unsafe" => return self.fail("`unsafe` isn't supported in a component: move it to a function of its own"),
            "async" | "await" => return self.fail("components and their handlers are not async: call the function, the browser waits for it"),
            _ if KEYWORDS.contains(&w) && !matches!(w, "crate" | "super") => {
                return self.fail(format!("expected an expression, found `{}`", w));
            }
            _ => {}
        }
        // A path
        let mut path = vec![self.ident()?];
        if !self.no_arrow && path.len() == 1 && self.b[skip_trivia(self.b, self.pos)..].starts_with(b"=>") {
            let p = Pat { span: Span { start, end: self.pos }, kind: PatKind::Bind(path.remove(0), false, None), ty: None };
            self.expect("=>")?;
            return self.closure_body(start, vec![p]);
        }
        while self.at("::") {
            self.pos += 2;
            if self.at("<") {
                let mut depth = 0;
                while self.pos < self.b.len() {
                    match self.peek() {
                        b'<' => depth += 1,
                        b'>' => depth -= 1,
                        _ => {}
                    }
                    self.pos += 1;
                    if depth == 0 {
                        break;
                    }
                }
                continue;
            }
            path.push(self.ident()?);
        }
        if self.at("!") && !self.at("!=") {
            self.pos += 1;
            self.trivia();
            return self.macro_call(start, path.join("::"));
        }
        let upper = path.last().is_some_and(|n| n.starts_with(|c: char| c.is_uppercase()));
        if upper && !self.no_struct {
            let save = self.pos;
            if self.eat("{") && self.struct_ahead() {
                return self.inner(|p| p.struct_lit(start, path));
            }
            self.pos = save;
        }
        Ok(self.mk(start, Kind::Path(path)))
    }

    /// After `Name {`: whether fields follow.
    fn struct_ahead(&self) -> bool {
        let i = skip_trivia(self.b, self.pos);
        if matches!(self.b.get(i), Some(b'}')) || self.src[i..].starts_with("..") {
            return true;
        }
        let mut e = i;
        while e < self.b.len() && is_ident_byte(self.b[e]) {
            e += 1;
        }
        let n = skip_trivia(self.b, e);
        e > i && (matches!(self.b.get(n), Some(b',') | Some(b'}')) || (self.b.get(n) == Some(&b':') && self.b.get(n + 1) != Some(&b':')))
    }

    fn struct_lit(&mut self, start: usize, path: Vec<String>) -> Res<Expr> {
        let mut fields = Vec::new();
        let mut base = None;
        while !self.eat("}") {
            if self.eat("..") {
                base = Some(Box::new(self.expr()?));
                self.expect("}")?;
                break;
            }
            self.trivia();
            let s = self.pos;
            let name = self.ident()?;
            let value = if self.eat(":") { self.expr()? } else { self.mk(s, Kind::Path(vec![name.clone()])) };
            fields.push((name, value));
            if !self.eat(",") {
                self.expect("}")?;
                break;
            }
        }
        Ok(self.mk(start, Kind::Struct(path, fields, base)))
    }

    fn array(&mut self, start: usize, close: &str) -> Res<Expr> {
        self.inner(|p| {
            if p.eat(close) {
                return Ok(p.mk(start, Kind::Array(vec![])));
            }
            let first = p.expr()?;
            if p.eat(";") {
                let n = p.expr()?;
                p.expect(close)?;
                return Ok(p.mk(start, Kind::Repeat(Box::new(first), Box::new(n))));
            }
            let mut all = vec![first];
            while p.eat(",") {
                p.trivia();
                if p.at(close) {
                    break;
                }
                all.push(p.expr()?);
            }
            p.expect(close)?;
            Ok(p.mk(start, Kind::Array(all)))
        })
    }

    fn macro_call(&mut self, start: usize, name: String) -> Res<Expr> {
        let open = self.peek();
        let close = match open {
            b'(' => ")",
            b'[' => "]",
            b'{' => "}",
            _ => return self.fail("expected `(` after the macro's name"),
        };
        let end = skip_balanced(self.b, self.pos);
        match name.as_str() {
            "vec" => {
                self.pos += 1;
                let mut e = self.array(start, close)?;
                e.span.start = start;
                Ok(e)
            }
            "format" | "println" | "eprintln" | "print" | "eprint" | "panic" | "todo" | "unimplemented" | "unreachable"
            | "dbg" | "assert" | "assert_eq" | "assert_ne" | "debug_assert" | "write" | "writeln" | "cx" | "concat" => {
                self.pos += 1;
                let args = self.macro_args(close)?;
                Ok(self.mk(start, Kind::Macro(name, args)))
            }
            "matches" => {
                self.pos += 1;
                self.inner(|p| {
                    let e = p.expr()?;
                    p.expect(",")?;
                    let pat = p.pattern()?;
                    let guard = if p.word("if") { Some(Box::new(p.expr()?)) } else { None };
                    p.eat(",");
                    p.expect(close)?;
                    Ok(p.mk(start, Kind::Matches(Box::new(e), pat, guard)))
                })
            }
            _ => {
                let mut names = Vec::new();
                collect_names(self.src, self.pos + 1, end - 1, &mut names);
                self.pos = end;
                Ok(self.mk(start, Kind::OtherMacro(name, names)))
            }
        }
    }

    /// `format!("{x}", x = value)`: a named argument is an assignment here.
    fn macro_args(&mut self, close: &str) -> Res<Vec<Expr>> {
        self.list(close)
    }

    fn number(&mut self) -> Res<Expr> {
        let start = self.pos;
        let mut float = false;
        if self.at("0x") || self.at("0b") || self.at("0o") {
            self.pos += 2;
            while is_ident_byte(self.peek()) {
                self.pos += 1;
            }
            let t = self.src[start..self.pos].replace('_', "");
            let t = ["i128", "u128", "isize", "usize", "i64", "u64", "i32", "u32", "i16", "u16", "i8", "u8"]
                .iter()
                .find_map(|s| t.strip_suffix(s))
                .unwrap_or(&t)
                .to_string();
            return Ok(self.mk(start, Kind::Int(t)));
        }
        while self.peek().is_ascii_digit() || self.peek() == b'_' {
            self.pos += 1;
        }
        if self.peek() == b'.' {
            let n = *self.b.get(self.pos + 1).unwrap_or(&0);
            if n.is_ascii_digit() || !(n == b'.' || is_ident_byte(n)) {
                float = true;
                self.pos += 1;
                while self.peek().is_ascii_digit() || self.peek() == b'_' {
                    self.pos += 1;
                }
            }
        }
        if matches!(self.peek(), b'e' | b'E') {
            let mut p = self.pos + 1;
            if matches!(self.b.get(p), Some(b'+') | Some(b'-')) {
                p += 1;
            }
            if self.b.get(p).is_some_and(u8::is_ascii_digit) {
                float = true;
                self.pos = p;
                while self.peek().is_ascii_digit() || self.peek() == b'_' {
                    self.pos += 1;
                }
            }
        }
        let mut text = self.src[start..self.pos].replace('_', "");
        let suffix = self.peek_word();
        if !suffix.is_empty() {
            self.pos += suffix.len();
            match suffix.trim_start_matches('_') {
                "f64" | "f32" => float = true,
                "i8" | "i16" | "i32" | "i64" | "i128" | "isize" | "u8" | "u16" | "u32" | "u64" | "u128" | "usize" => {}
                _ => return self.fail_at(start, "this isn't a number"),
            }
        }
        if text.ends_with('.') {
            text.push('0');
        }
        Ok(self.mk(start, if float { Kind::Float(text) } else { Kind::Int(text) }))
    }

    // --- markup -------------------------------------------------------------------------------------------------------

    fn element(&mut self) -> Res<Element> {
        self.depth += 1;
        if self.depth > 400 {
            return self.fail("this markup is nested too deeply");
        }
        let e = self.inner(|p| p.element_inner());
        self.depth -= 1;
        e
    }

    fn element_inner(&mut self) -> Res<Element> {
        let start = self.pos;
        self.pos += 1;
        let tag_start = self.pos;
        while self.peek().is_ascii_alphanumeric() || matches!(self.peek(), b'-' | b'_' | b':') {
            self.pos += 1;
        }
        let tag = self.src[tag_start..self.pos].to_string();
        let fragment = tag.is_empty();
        let component = tag.starts_with(|c: char| c.is_ascii_uppercase());
        let mut attrs: Vec<Attr> = Vec::new();
        let mut closed = false;
        loop {
            while self.peek().is_ascii_whitespace() {
                self.pos += 1;
            }
            let at = self.pos;
            if self.at("/>") {
                self.pos += 2;
                closed = true;
                break;
            }
            if self.at(">") {
                self.pos += 1;
                break;
            }
            if self.at("{/*") {
                self.pos = skip_balanced(self.b, self.pos);
                continue;
            }
            while is_ident_byte(self.peek()) || matches!(self.peek(), b'-' | b':' | b'.') {
                self.pos += 1;
            }
            if self.pos == at || fragment {
                return self.fail(format!("expected an attribute, `>` or `/>` in <{}>", tag));
            }
            let name = self.src[at..self.pos].to_string();
            let value = if self.eat("=") {
                self.trivia();
                match self.peek() {
                    q @ (b'"' | b'\'') => {
                        self.pos += 1;
                        let s = self.pos;
                        while self.pos < self.b.len() && self.peek() != q {
                            self.pos += 1;
                        }
                        if self.pos >= self.b.len() {
                            return self.fail_at(at, "the value of this attribute never ends");
                        }
                        let v = entities(&self.src[s..self.pos]);
                        self.pos += 1;
                        AttrValue::Str(v)
                    }
                    b'{' => {
                        self.pos += 1;
                        let e = self.inner(|p| p.expr())?;
                        self.expect("}")?;
                        AttrValue::Expr(e)
                    }
                    _ => return self.fail("the value of an attribute is \"text\" or {an expression}"),
                }
            } else {
                AttrValue::True
            };
            if attrs.iter().any(|a| a.name == name) {
                return self.fail_at(at, format!("`{}` is given twice", name));
            }
            attrs.push(Attr { name, span: Span { start: at, end: self.pos }, value });
        }
        let mut el = Element { span: Span { start, end: self.pos }, tag, fragment, component, attrs, children: vec![] };
        if closed || (!component && VOID_ELEMENTS.contains(&el.tag.as_str())) {
            return Ok(el);
        }
        loop {
            let at = self.pos;
            if at >= self.b.len() {
                return self.fail_at(start, format!("<{}> is never closed", el.tag));
            }
            if self.at("</") {
                self.pos += 2;
                let s = self.pos;
                while !matches!(self.peek(), b'>' | 0) {
                    self.pos += 1;
                }
                let found = self.src[s..self.pos].trim();
                if found != el.tag {
                    return self.fail_at(at, format!("expected </{}>, found </{}>", el.tag, found));
                }
                self.expect(">")?;
                break;
            }
            if self.at("<!--") {
                match self.src[at..].find("-->") {
                    Some(n) => self.pos = at + n + 3,
                    None => return self.fail("this comment never ends"),
                }
                continue;
            }
            if self.peek() == b'<' {
                if !(self.at("<>") || self.b.get(at + 1).is_some_and(u8::is_ascii_alphabetic)) {
                    return self.fail("a `<` in text is written as &lt;");
                }
                el.children.push(Child::Element(self.element()?));
                continue;
            }
            if self.peek() == b'{' {
                self.pos += 1;
                self.trivia();
                if self.eat("}") {
                    continue; // {/* a comment */}
                }
                let e = self.inner(|p| p.expr())?;
                self.expect("}")?;
                el.children.push(Child::Expr(e));
                continue;
            }
            while !matches!(self.peek(), b'<' | b'{' | 0) {
                self.pos += 1;
            }
            let text = text_of(&self.src[at..self.pos]);
            if !text.is_empty() {
                el.children.push(Child::Text(text, at));
            }
        }
        el.span.end = self.pos;
        Ok(el)
    }
}

/// Text between tags: lines are joined by a space, and what is only line breaks and indentation is nothing.
fn text_of(raw: &str) -> String {
    if !raw.contains('\n') {
        return entities(raw);
    }
    let parts: Vec<&str> = raw.split('\n').collect();
    let last = parts.len() - 1;
    let mut out: Vec<&str> = Vec::new();
    for (i, p) in parts.iter().enumerate() {
        let p = if i == 0 { p.trim_end() } else if i == last { p.trim_start() } else { p.trim() };
        if !p.trim().is_empty() {
            out.push(p);
        }
    }
    entities(&out.join(" "))
}

fn entities(s: &str) -> String {
    if !s.contains('&') {
        return s.to_string();
    }
    let mut out = String::new();
    let mut rest = s;
    while let Some(i) = rest.find('&') {
        out.push_str(&rest[..i]);
        rest = &rest[i..];
        let known = [
            ("&amp;", "&"),
            ("&lt;", "<"),
            ("&gt;", ">"),
            ("&quot;", "\""),
            ("&#39;", "'"),
            ("&apos;", "'"),
            ("&nbsp;", "\u{a0}"),
            ("&copy;", "\u{a9}"),
            ("&middot;", "\u{b7}"),
            ("&ndash;", "\u{2013}"),
            ("&mdash;", "\u{2014}"),
            ("&hellip;", "\u{2026}"),
            ("&times;", "\u{d7}"),
            ("&rarr;", "\u{2192}"),
            ("&larr;", "\u{2190}"),
            ("&laquo;", "\u{ab}"),
            ("&raquo;", "\u{bb}"),
        ];
        if let Some((k, v)) = known.iter().find(|(k, _)| rest.starts_with(k)) {
            out.push_str(v);
            rest = &rest[k.len()..];
            continue;
        }
        if let Some(end) = rest.find(';').filter(|e| rest.starts_with("&#") && *e < 12) {
            let n = &rest[2..end];
            let code = match n.strip_prefix(['x', 'X']) {
                Some(h) => u32::from_str_radix(h, 16).ok(),
                None => n.parse().ok(),
            };
            if let Some(c) = code.and_then(char::from_u32) {
                out.push(c);
                rest = &rest[end + 1..];
                continue;
            }
        }
        out.push('&');
        rest = &rest[1..];
    }
    out.push_str(rest);
    out
}

/// The text a string literal stands for.
fn unquote(lit: &str) -> Option<String> {
    if let Some(r) = lit.strip_prefix('r') {
        let h = r.len() - r.trim_start_matches('#').len();
        return r.get(h + 1..r.len() - h - 1).map(str::to_string);
    }
    let body = lit.strip_prefix('"')?.strip_suffix('"')?;
    let mut out = String::new();
    let mut it = body.chars().peekable();
    while let Some(c) = it.next() {
        if c != '\\' {
            if c != '\r' {
                out.push(c);
            }
            continue;
        }
        match it.next()? {
            'n' => out.push('\n'),
            't' => out.push('\t'),
            'r' => out.push('\r'),
            '0' => out.push('\0'),
            '\\' => out.push('\\'),
            '"' => out.push('"'),
            '\'' => out.push('\''),
            'x' => {
                let h: String = [it.next()?, it.next()?].iter().collect();
                out.push(char::from_u32(u32::from_str_radix(&h, 16).ok()?)?);
            }
            'u' => {
                if it.next()? != '{' {
                    return None;
                }
                let mut h = String::new();
                loop {
                    match it.next()? {
                        '}' => break,
                        '_' => {}
                        d => h.push(d),
                    }
                }
                out.push(char::from_u32(u32::from_str_radix(&h, 16).ok()?)?);
            }
            '\n' => {
                while it.peek().is_some_and(|c| c.is_whitespace()) {
                    it.next();
                }
            }
            _ => return None,
        }
    }
    Some(out)
}

/// The names in a piece of Rust that isn't read further (and those in its strings, as `{name}` is one).
pub fn collect_names(src: &str, from: usize, to: usize, out: &mut Vec<String>) {
    let b = src.as_bytes();
    let mut i = from;
    while i < to {
        let t = skip_trivia(b, i);
        if t > i {
            i = t;
            continue;
        }
        if b[i].is_ascii_alphabetic() || b[i] == b'_' {
            let s = i;
            while i < to && is_ident_byte(b[i]) {
                i += 1;
            }
            if s == 0 || b[s - 1] != b'.' {
                out.push(src[s..i].to_string());
            }
            continue;
        }
        i += 1;
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn body(src: &str) -> Block {
        match Parser::new(src, 0, 0).block() {
            Ok(b) => b,
            Err(e) => panic!("{} at {:?}", e.message, &src[e.at..]),
        }
    }

    #[test]
    fn reads_rust_with_markup() {
        let b = body(
            r##"{
            let mut n: i64 = state(0);
            let Some(user) = find(1) else { return (<p>no</p>); };
            let names = rows.iter().filter(|r| r.id > 3 && !r.off).map(|r| r.name.clone()).collect::<Vec<_>>();
            let t = match n { 0 => "none", 1..=9 if n < 5 => { "few" } Kind::A | Kind::B => "k", _ => "many" };
            if let Some(x) = open && x > 2 { label = "a"; } else if n == 1 { } else { n += 1; }
            for (i, r) in rows.iter().enumerate() { total += r.n as f64 * 1.5; }
            let p = Point { x: 1, y, ..base };
            return (
                <main class="a" hidden>
                    Don't {n} "quote <b>{if n > 0 { <i>{names.len()}</i> } else { <i/> }}</b>
                    {rows.iter().map(|r| <li key={r.id} onClick={|| { n = r.id; save(r.id); }}>{r.name}</li>)}
                    {/* note */}
                    <input value={n > 3 ? "x" : "y"} style={{ "width": w }} onInput={(e) => n = e.target.value}>
                    <>a &amp; b</>
                </main>
            );
        }"##,
        );
        assert_eq!(b.stmts.len(), 8);
    }

    #[test]
    fn errors_have_a_place() {
        for (src, what) in [
            ("{ return (<p>a</b>); }", "expected </p>"),
            ("{ let x = 'abc'; }", "double quotes"),
            ("{ let x = f().await; }", "not async"),
            ("{ foo bar }", "expected `;`"),
        ] {
            let e = Parser::new(src, 0, 0).block().unwrap_err();
            assert!(e.message.contains(what), "{}: {}", src, e.message);
        }
    }
}

/// Heuristic that distinguishes JSX `<tag ...>` / `<>` from Rust generics (`Vec<String>`, `::<i64>`)
/// and comparison operators (`x < y`).
fn looks_like_jsx_start(source: &str, lt_pos: usize) -> bool {
    let bytes = source.as_bytes();
    if lt_pos >= bytes.len() || bytes[lt_pos] != b'<' {
        return false;
    }

    // Check what precedes `<` (skipping whitespace)
    let mut prev = lt_pos;
    while prev > 0 && bytes[prev - 1].is_ascii_whitespace() {
        prev -= 1;
    }
    if prev > 0 {
        let ch = bytes[prev - 1];
        if ch.is_ascii_alphanumeric() || ch == b'_' {
            // Only allowed if the preceding identifier is a keyword like `return` or `else`
            let mut wstart = prev - 1;
            while wstart > 0 && (bytes[wstart - 1].is_ascii_alphanumeric() || bytes[wstart - 1] == b'_') {
                wstart -= 1;
            }
            let word = &source[wstart..prev];
            if !matches!(word, "return" | "else" | "in" | "match") {
                return false;
            }
        } else if ch == b')' || ch == b']' || ch == b'"' || ch == b'\'' {
            return false;
        } else if ch == b':' && prev >= 2 && bytes[prev - 2] == b':' {
            // Turbofish `::<T>`
            return false;
        } else if !matches!(ch, b'(' | b'{' | b'=' | b',' | b';' | b'?' | b':' | b'>' | b'|' | b'[') {
            return false;
        }
    }

    // Check what follows `<`
    if lt_pos + 1 >= bytes.len() {
        return false;
    }
    // Fragment `<>`
    if bytes[lt_pos + 1] == b'>' {
        return true;
    }
    if !bytes[lt_pos + 1].is_ascii_alphabetic() {
        return false;
    }
    // Scan tag name
    let mut p = lt_pos + 1;
    while p < bytes.len() && is_tag_name_byte(bytes[p]) {
        p += 1;
    }
    if p >= bytes.len() {
        return false;
    }
    // Must be followed by whitespace, `>`, or `/>`
    if bytes[p] == b'>' || (bytes[p] == b'/' && p + 1 < bytes.len() && bytes[p + 1] == b'>') {
        return true;
    }
    if bytes[p].is_ascii_whitespace() {
        // Peek past whitespace: should see `>`, `/>`, or an attribute name (letter/underscore)
        let mut q = p;
        while q < bytes.len() && bytes[q].is_ascii_whitespace() {
            q += 1;
        }
        if q < bytes.len() {
            return bytes[q] == b'>'
                || (bytes[q] == b'/' && q + 1 < bytes.len() && bytes[q + 1] == b'>')
                || bytes[q].is_ascii_alphabetic()
                || bytes[q] == b'_';
        }
    }
    false
}

fn is_tag_name_byte(b: u8) -> bool {
    b.is_ascii_alphanumeric() || matches!(b, b'-' | b'_' | b'.' | b':')
}
