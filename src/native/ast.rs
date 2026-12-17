//! The Rust (and markup) of a component's body, as `parse.rs` reads it. Every node knows its place in the `.lynrs` file.

/// A part of the file: `[start, end)` in bytes.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub struct Span {
    pub start: usize,
    pub end: usize,
}

#[derive(Debug, Clone)]
pub struct Expr {
    pub id: u32,
    pub span: Span,
    pub kind: Kind,
}

#[derive(Debug, Clone)]
pub enum Kind {
    Int(String),
    Float(String),
    Str(String),
    Char(char),
    Bool(bool),
    /// `name`, `Kind::A`, `i64::MAX` (generic arguments left out)
    Path(Vec<String>),
    /// `-`, `!`, `*`
    Unary(&'static str, Box<Expr>),
    /// `&x`, `&mut x`
    Ref(bool, Box<Expr>),
    Binary(&'static str, Box<Expr>, Box<Expr>),
    /// `=`, `+=`, ...
    Assign(&'static str, Box<Expr>, Box<Expr>),
    Range(Option<Box<Expr>>, Option<Box<Expr>>, bool),
    Cast(Box<Expr>, String),
    Call(Box<Expr>, Vec<Expr>),
    /// The receiver, the name, what is between `::<` and `>`, the arguments
    Method(Box<Expr>, String, Option<String>, Vec<Expr>),
    Field(Box<Expr>, String),
    Index(Box<Expr>, Box<Expr>),
    Try(Box<Expr>),
    If(Box<Expr>, Block, Option<Box<Expr>>),
    /// `let pat = value` in the condition of an `if` or a `while`
    Let(Pat, Box<Expr>),
    Match(Box<Expr>, Vec<Arm>),
    Block(Block),
    While(Box<Expr>, Block),
    For(Pat, Box<Expr>, Block),
    Loop(Block),
    Closure(Vec<Pat>, Box<Expr>),
    /// A macro whose arguments are expressions: `format!`, `vec!`, `println!`...
    Macro(String, Vec<Expr>),
    /// `vec![x; n]`, `[x; n]`
    Repeat(Box<Expr>, Box<Expr>),
    /// `matches!(x, pat if guard)`
    Matches(Box<Expr>, Pat, Option<Box<Expr>>),
    /// Any other macro: the names in it
    OtherMacro(String, Vec<String>),
    Struct(Vec<String>, Vec<(String, Expr)>, Option<Box<Expr>>),
    Tuple(Vec<Expr>),
    Array(Vec<Expr>),
    Paren(Box<Expr>),
    /// `cond ? a : b` (not Rust: written as `if cond { a } else { b }`)
    Ternary(Box<Expr>, Box<Expr>, Box<Expr>),
    /// `{ "name": value }` for `class`, `style` and `cx()`
    Object(Vec<(String, Expr)>),
    Return(Option<Box<Expr>>),
    Break(Option<Box<Expr>>),
    Continue,
    Jsx(Box<Element>),
}

#[derive(Debug, Clone)]
pub struct Block {
    pub span: Span,
    pub stmts: Vec<Stmt>,
}

#[derive(Debug, Clone)]
pub struct Stmt {
    pub span: Span,
    pub kind: StmtKind,
}

#[derive(Debug, Clone)]
pub enum StmtKind {
    /// The pattern, the type as written, the value, the block of `else`
    Let(Pat, Option<String>, Option<Expr>, Option<Block>),
    /// An expression, and whether a `;` follows it
    Expr(Expr, bool),
    /// `fn`, `struct`, `use`... inside a body: the names in it
    Item(Vec<String>),
}

#[derive(Debug, Clone)]
pub struct Arm {
    pub pat: Pat,
    pub guard: Option<Expr>,
    pub body: Expr,
}

#[derive(Debug, Clone)]
pub struct Pat {
    pub span: Span,
    pub kind: PatKind,
    /// `n: i64`, of a closure's parameter
    pub ty: Option<String>,
}

#[derive(Debug, Clone)]
pub enum PatKind {
    Wild,
    Rest,
    /// The name, whether it is `mut`, and the pattern after `@`
    Bind(String, bool, Option<Box<Pat>>),
    Lit(Box<Expr>),
    Range(Option<Box<Expr>>, Option<Box<Expr>>, bool),
    Path(Vec<String>),
    TupleStruct(Vec<String>, Vec<Pat>),
    Struct(Vec<String>, Vec<(String, Pat)>),
    Tuple(Vec<Pat>),
    Slice(Vec<Pat>),
    Ref(Box<Pat>),
    Or(Vec<Pat>),
}

#[derive(Debug, Clone)]
pub struct Element {
    pub span: Span,
    pub tag: String,
    pub fragment: bool,
    pub component: bool,
    pub attrs: Vec<Attr>,
    pub children: Vec<Child>,
}

#[derive(Debug, Clone)]
pub struct Attr {
    pub name: String,
    pub span: Span,
    pub value: AttrValue,
}

#[derive(Debug, Clone)]
pub enum AttrValue {
    True,
    Str(String),
    Expr(Expr),
}

#[derive(Debug, Clone)]
pub enum Child {
    Text(String, usize),
    Expr(Expr),
    Element(Element),
}

impl Attr {
    pub fn is_event(&self) -> bool {
        let b = self.name.as_bytes();
        b.len() > 2 && b[0] == b'o' && b[1] == b'n' && b[2].is_ascii_uppercase()
    }
}

impl Element {
    pub fn attr(&self, name: &str) -> Option<&Attr> {
        self.attrs.iter().find(|a| a.name == name)
    }
}

impl Expr {
    /// Without the parentheses, references and blocks of one expression around it.
    pub fn bare(&self) -> &Expr {
        match &self.kind {
            Kind::Paren(e) | Kind::Ref(_, e) => e.bare(),
            Kind::Block(b) => match b.only() {
                Some(e) => e.bare(),
                None => self,
            },
            _ => self,
        }
    }

    pub fn name(&self) -> Option<&str> {
        match &self.bare().kind {
            Kind::Path(p) if p.len() == 1 => Some(&p[0]),
            _ => None,
        }
    }

    /// Calls `f` with the expressions directly inside this one.
    pub fn children<'a>(&'a self, f: &mut dyn FnMut(&'a Expr)) {
        fn pat<'a>(p: &'a Pat, f: &mut dyn FnMut(&'a Expr)) {
            match &p.kind {
                PatKind::Lit(e) => f(e),
                PatKind::Range(a, b, _) => {
                    if let Some(e) = a {
                        f(e)
                    }
                    if let Some(e) = b {
                        f(e)
                    }
                }
                PatKind::Bind(_, _, Some(p)) | PatKind::Ref(p) => pat(p, f),
                PatKind::TupleStruct(_, ps) | PatKind::Tuple(ps) | PatKind::Slice(ps) | PatKind::Or(ps) => {
                    ps.iter().for_each(|p| pat(p, f))
                }
                PatKind::Struct(_, fs) => fs.iter().for_each(|(_, p)| pat(p, f)),
                _ => {}
            }
        }
        match &self.kind {
            Kind::Unary(_, e)
            | Kind::Ref(_, e)
            | Kind::Cast(e, _)
            | Kind::Field(e, _)
            | Kind::Try(e)
            | Kind::Paren(e) => f(e),
            Kind::Binary(_, a, b) | Kind::Assign(_, a, b) | Kind::Index(a, b) | Kind::Repeat(a, b) => {
                f(a);
                f(b)
            }
            Kind::Range(a, b, _) => {
                if let Some(e) = a {
                    f(e)
                }
                if let Some(e) = b {
                    f(e)
                }
            }
            Kind::Call(a, args) => {
                f(a);
                args.iter().for_each(f)
            }
            Kind::Method(a, _, _, args) => {
                f(a);
                args.iter().for_each(f)
            }
            Kind::If(c, b, e) => {
                f(c);
                b.exprs(f);
                if let Some(e) = e {
                    f(e)
                }
            }
            Kind::Let(p, e) => {
                f(e);
                pat(p, f)
            }
            Kind::Match(s, arms) => {
                f(s);
                for a in arms {
                    pat(&a.pat, f);
                    if let Some(g) = &a.guard {
                        f(g)
                    }
                    f(&a.body)
                }
            }
            Kind::Block(b) | Kind::Loop(b) => b.exprs(f),
            Kind::While(c, b) => {
                f(c);
                b.exprs(f)
            }
            Kind::For(_, e, b) => {
                f(e);
                b.exprs(f)
            }
            Kind::Closure(_, e) => f(e),
            Kind::Macro(_, es) | Kind::Tuple(es) | Kind::Array(es) => es.iter().for_each(f),
            Kind::Matches(e, p, g) => {
                f(e);
                pat(p, f);
                if let Some(g) = g {
                    f(g)
                }
            }
            Kind::Struct(_, fs, base) => {
                fs.iter().for_each(|(_, e)| f(e));
                if let Some(e) = base {
                    f(e)
                }
            }
            Kind::Ternary(a, b, c) => {
                f(a);
                f(b);
                f(c)
            }
            Kind::Object(fs) => fs.iter().for_each(|(_, e)| f(e)),
            Kind::Return(e) | Kind::Break(e) => {
                if let Some(e) = e {
                    f(e)
                }
            }
            Kind::Jsx(el) => el.exprs(f),
            _ => {}
        }
    }

    /// Whether `test` is true of this expression or one inside it.
    pub fn any(&self, test: &mut dyn FnMut(&Expr) -> bool) -> bool {
        if test(self) {
            return true;
        }
        let mut found = false;
        self.children(&mut |e| {
            if !found {
                found = e.any(test)
            }
        });
        found
    }

    pub fn has_markup(&self) -> bool {
        self.any(&mut |e| matches!(e.kind, Kind::Jsx(_)))
    }
}

impl Block {
    /// The expression of a block that is only that.
    pub fn only(&self) -> Option<&Expr> {
        match self.stmts.as_slice() {
            [Stmt { kind: StmtKind::Expr(e, false), .. }] => Some(e),
            _ => None,
        }
    }

    pub fn exprs<'a>(&'a self, f: &mut dyn FnMut(&'a Expr)) {
        for s in &self.stmts {
            match &s.kind {
                StmtKind::Let(_, _, e, b) => {
                    if let Some(e) = e {
                        f(e)
                    }
                    if let Some(b) = b {
                        b.exprs(f)
                    }
                }
                StmtKind::Expr(e, _) => f(e),
                StmtKind::Item(_) => {}
            }
        }
    }
}

impl Element {
    pub fn exprs<'a>(&'a self, f: &mut dyn FnMut(&'a Expr)) {
        for a in &self.attrs {
            if let AttrValue::Expr(e) = &a.value {
                f(e)
            }
        }
        for c in &self.children {
            match c {
                Child::Expr(e) => f(e),
                Child::Element(el) => el.exprs(f),
                Child::Text(..) => {}
            }
        }
    }
}

impl Pat {
    /// The names it gives a value to, and whether they are `mut`.
    pub fn names(&self, out: &mut Vec<(String, bool)>) {
        match &self.kind {
            PatKind::Bind(n, m, sub) => {
                out.push((n.clone(), *m));
                if let Some(p) = sub {
                    p.names(out)
                }
            }
            PatKind::TupleStruct(_, ps) | PatKind::Tuple(ps) | PatKind::Slice(ps) => {
                ps.iter().for_each(|p| p.names(out))
            }
            PatKind::Or(ps) => {
                if let Some(p) = ps.first() {
                    p.names(out)
                }
            }
            PatKind::Struct(_, fs) => fs.iter().for_each(|(_, p)| p.names(out)),
            PatKind::Ref(p) => p.names(out),
            _ => {}
        }
    }
}
