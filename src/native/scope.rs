//! The names of a component: its parameters, its state, its locals, and which of them depend on state.
//!
//! What depends on state is the browser's to compute again (`dynamic`); everything else is the server's, and the
//! browser gets its value. A local depends on state through its values, through the conditions around them, and by
//! being declared where the server may not come at the first render (after a `return` that depends on state).

use std::collections::{BTreeMap, BTreeSet};

use super::ast::*;
use super::items::{is_request, Func};
use super::ty::{Ty, Types, INT};

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum DeclKind {
    Param,
    State,
    Local,
    /// `let save = |x| { ... };`
    Closure,
    /// Of a pattern, a loop or a closure
    Bound,
    /// The fifth name of `call()`: starts the request
    Runner,
}

/// `live("channel", f(args))`
#[derive(Debug, Clone)]
pub struct Live<'a> {
    /// `job:*` for a channel that `format!` names
    pub channel: String,
    pub named: Option<&'a Expr>,
    pub f: String,
    pub args: &'a [Expr],
}

#[derive(Debug)]
pub struct Decl<'a> {
    pub name: String,
    pub kind: DeclKind,
    pub ty: Ty,
    /// The code that can read it: `[after, scope_end)`
    pub after: usize,
    pub scope_end: usize,
    pub pos: usize,
    pub deps: BTreeSet<usize>,
    pub dynamic: bool,
    pub needed: bool,
    /// Where it is given a value after its declaration
    pub writes: Vec<usize>,
    pub closure: Option<&'a Expr>,
    /// Of a `state()`: where the body first changes it, and whether code that runs later (an event handler) does
    changed_in_body: Option<usize>,
    changed_later: bool,
    /// What its `let` gives it
    pub init: Option<&'a Expr>,
    pub js: String,
    /// `context("name", ...)`
    pub context: Option<String>,
    /// `live("channel", load(...))`: the channel, the function, its arguments
    pub live: Option<Live<'a>>,
    /// Of a runner: which of `Scope::calls`
    pub runner: usize,
}

/// `let (data, status, ..) = call(get("/api/rows"));`
pub struct Call<'a> {
    pub at: usize,
    /// The name each slot is given, as `runtime/call.js` calls them
    pub slots: Vec<(&'static str, usize)>,
    /// `get`, `post`... of a URL; or the closure
    pub method: &'static str,
    pub target: &'a Expr,
    /// `.body(...)`, `.header(name, value)`, `.credentials(...)`, `.lazy(...)`, `.initial(...)`
    pub options: Vec<(&'a str, &'a [Expr])>,
}

pub const CALL_SLOTS: [&str; 8] = ["data", "status", "error", "loading", "run", "progress", "errorData", "code"];
const METHODS: &[&str] = &["get", "post", "put", "patch", "delete"];

impl<'a> Call<'a> {
    pub fn option(&self, name: &str) -> Option<&'a [Expr]> {
        self.options.iter().find(|o| o.0 == name).map(|o| o.1)
    }

    pub fn read(args: &'a [Expr]) -> Result<Call<'a>, (usize, String)> {
        let how = "write call(get(\"/api/rows\")), call(post(\"/api/rows\").body(...)) or call(|x| save(x))";
        let [e] = args else { return Err((args.first().map_or(0, |a| a.span.start), how.to_string())) };
        let mut e: &'a Expr = e;
        let mut options: Vec<(&str, &[Expr])> = Vec::new();
        while let Kind::Method(x, n, _, a) = &e.kind {
            let want = match n.as_str() {
                "body" | "credentials" | "initial" => 1..=1,
                "header" => 2..=2,
                "lazy" => 0..=1,
                _ => break,
            };
            if !want.contains(&a.len()) {
                return Err((e.span.start, format!(".{}() takes {} here", n, if n == "header" { "a name and a value" } else { "one value" })));
            }
            options.insert(0, (n, a));
            e = x;
        }
        match &e.kind {
            Kind::Closure(..) => {
                if let Some(o) = options.iter().find(|o| !matches!(o.0, "lazy" | "initial")) {
                    return Err((e.span.start, format!(".{}() is for a URL, not for a function", o.0)));
                }
                Ok(Call { at: e.span.start, slots: vec![], method: "", target: e, options })
            }
            Kind::Call(f, a) if a.len() == 1 && f.name().is_some_and(|n| METHODS.contains(&n)) => {
                let method = METHODS.iter().find(|m| f.name() == Some(m)).unwrap();
                Ok(Call { at: e.span.start, slots: vec![], method, target: &a[0], options })
            }
            _ => Err((e.span.start, how.to_string())),
        }
    }

    /// The function of the project that a closure only passes its values to.
    pub fn passes_to(&self) -> Option<(&'a str, &'a [Expr])> {
        let Kind::Closure(_, body) = &self.target.kind else { return None };
        match &body.bare().kind {
            Kind::Call(f, a) => f.name().map(|n| (n, a.as_slice())),
            _ => None,
        }
    }
}

/// The type in `call::<Vec<Row>>(...)`.
pub fn turbofish<'s>(src: &'s str, e: &Expr) -> Option<&'s str> {
    let Kind::Call(f, _) = &e.kind else { return None };
    src[f.span.start..f.span.end].split_once("::<").and_then(|(_, t)| t.trim_end().strip_suffix('>'))
}

pub struct Scope<'a> {
    src: &'a str,
    pub types: &'a Types,
    pub calls: Vec<Call<'a>>,
    pub decls: Vec<Decl<'a>>,
    pub by_name: BTreeMap<String, Vec<usize>>,
    /// Each `return` (and the expression at the end), with what decides whether it is reached
    pub rets: Vec<(Option<&'a Expr>, usize, BTreeSet<usize>, bool)>,
    pub errors: Vec<(usize, &'static str, String)>,
    /// The type a `let` declares for its value
    pub wanted: BTreeMap<u32, Ty>,
    ctl: Vec<BTreeSet<usize>>,
    barrier: BTreeSet<usize>,
    loops: usize,
    closures: usize,
    /// Inside closures that run later than the body: event handlers, and what they call
    later: usize,
    /// The `state(...)` at the top, with what each declares
    states: Vec<(u32, usize)>,
    /// Those of variables that the body computes: no state, but locals like any other
    computed: BTreeSet<u32>,
    /// Declarations at the top of the body: the only place for state
    top: bool,
}

pub const HOOKS: &[&str] = &["state", "context", "live", "live_channel", "call"];

/// The names `{name}` in a format string.
pub fn template_names(t: &str) -> Vec<String> {
    let mut out = Vec::new();
    let mut it = t.char_indices().peekable();
    while let Some((i, c)) = it.next() {
        if c != '{' {
            continue;
        }
        if it.peek().map(|x| x.1) == Some('{') {
            it.next();
            continue;
        }
        let rest = &t[i + 1..];
        let end = rest.find(['}', ':']).unwrap_or(rest.len());
        let n = &rest[..end];
        if n.starts_with(|c: char| c.is_alphabetic() || c == '_') {
            out.push(n.to_string());
        }
        // `{:width$}`
        if let Some(close) = rest.find('}') {
            for part in rest[end.min(close)..close].split(|c: char| !(c.is_alphanumeric() || c == '_' || c == '$')) {
                if let Some(n) = part.strip_suffix('$') {
                    if n.starts_with(|c: char| c.is_alphabetic()) {
                        out.push(n.to_string());
                    }
                }
            }
        }
    }
    out
}

/// Calls `f` with each name read in `e` and its place.
pub fn each_name(e: &Expr, f: &mut dyn FnMut(&str, usize)) {
    match &e.kind {
        Kind::Path(p) if p.len() == 1 => f(&p[0], e.span.start),
        Kind::Macro(name, args) => {
            let at = if matches!(name.as_str(), "write" | "writeln" | "assert" | "debug_assert") { 1 } else { 0 };
            if let Some(Expr { kind: Kind::Str(t), span, .. }) = args.get(at) {
                for n in template_names(t) {
                    f(&n, span.start);
                }
            }
        }
        Kind::OtherMacro(_, names) => names.iter().for_each(|n| f(n, e.span.start)),
        Kind::Block(b) | Kind::Loop(b) | Kind::If(_, b, _) | Kind::While(_, b) | Kind::For(_, _, b) => {
            for s in &b.stmts {
                if let StmtKind::Item(names) = &s.kind {
                    names.iter().for_each(|n| f(n, s.span.start));
                }
            }
        }
        _ => {}
    }
    e.children(&mut |c| each_name(c, f));
}

/// Markup with a handler in it: only the browser can make it work.
pub fn has_handlers(e: &Expr) -> bool {
    fn el(x: &Element) -> bool {
        (!x.component && x.attrs.iter().any(Attr::is_event))
            || x.children.iter().any(|c| match c {
                Child::Element(e) => el(e),
                Child::Expr(e) => has_handlers(e),
                _ => false,
            })
    }
    match &e.kind {
        Kind::Jsx(x) => el(x),
        _ => {
            let mut found = false;
            e.children(&mut |c| found = found || has_handlers(c));
            found
        }
    }
}

/// The local a place belongs to: `x` of `x.rows[0]`
pub fn root_name(e: &Expr) -> Option<(&str, usize)> {
    match &e.kind {
        Kind::Path(p) if p.len() == 1 => Some((&p[0], e.span.start)),
        Kind::Field(x, _) | Kind::Index(x, _) | Kind::Paren(x) | Kind::Unary("*", x) | Kind::Ref(_, x) => root_name(x),
        _ => None,
    }
}

/// Methods that give an iterator over what they are called on.
pub const ITER_START: &[&str] = &["iter", "into_iter", "iter_mut", "chars", "lines", "split", "split_whitespace", "keys", "values", "bytes", "char_indices"];
/// Methods that give another iterator.
pub const ITER_MORE: &[&str] = &[
    "map", "filter", "filter_map", "flat_map", "take", "skip", "rev", "enumerate", "chain", "zip", "take_while",
    "skip_while", "cloned", "copied", "step_by", "flatten", "inspect", "peekable", "cycle", "map_while",
];
/// Methods that change what they are called on.
const CHANGES: &[&str] = &[
    "push", "push_str", "pop", "insert", "remove", "clear", "retain", "sort", "sort_by", "sort_by_key", "sort_unstable",
    "reverse", "truncate", "extend", "append", "dedup", "swap", "drain", "resize", "rotate_left", "rotate_right", "take",
    "replace", "get_or_insert", "get_or_insert_with", "push_back", "push_front", "pop_front", "pop_back", "fill",
    "iter_mut", "as_mut", "get_mut", "entry", "swap_remove", "split_off", "write_str", "set", "update",
];

/// Those that a handler can use on a state.
pub const STATE_CHANGES: &[&str] = &[
    "push", "push_str", "pop", "clear", "remove", "insert", "retain", "truncate", "reverse", "sort", "extend", "toggle", "push_back",
    "push_front",
];

pub fn only_in_handlers(name: &str) -> String {
    format!("`{}` is a state: it changes in an event handler, not while the component renders", name)
}

impl<'a> Scope<'a> {
    pub fn new(types: &'a Types, func: &'a Func, src: &'a str) -> Self {
        let mut s = Self::read(types, func, src, BTreeSet::new());
        // A `state()` that the body itself changes is computed: read again, `let mut x = state(first)` is `let mut x = first`
        let mut computed = BTreeSet::new();
        let mut twice = Vec::new();
        for (e, d) in &s.states {
            let d = &s.decls[*d];
            match d.changed_in_body {
                Some(at) if d.changed_later => twice.push((at, d.name.clone())),
                Some(_) => drop(computed.insert(*e)),
                None => {}
            }
        }
        if !computed.is_empty() {
            s = Self::read(types, func, src, computed);
        }
        for (at, n) in twice {
            s.errors.push((at, "LYNRS012", format!("state variable `{}` is computed in the component body and also changed in an event handler: change it in one place: compute it in the body, or let handlers change it and compute a second variable from it", n)));
        }
        s
    }

    fn read(types: &'a Types, func: &'a Func, src: &'a str, computed: BTreeSet<u32>) -> Self {
        let mut s = Scope {
            src,
            types,
            calls: vec![],
            decls: vec![],
            by_name: BTreeMap::new(),
            rets: vec![],
            errors: vec![],
            wanted: BTreeMap::new(),
            ctl: vec![],
            barrier: BTreeSet::new(),
            loops: 0,
            closures: 0,
            later: 0,
            states: vec![],
            computed,
            top: true,
        };
        let Some(code) = &func.code else { return s };
        for p in &func.params {
            let ty = if is_request(&p.ty) { Ty::Unknown } else { types.parse(&p.ty) };
            s.add(&p.name, DeclKind::Param, ty, code.span.start, code.span.start, code.span.end);
        }
        s.block(code, true);
        s.settle();
        s
    }

    fn add(&mut self, name: &str, kind: DeclKind, ty: Ty, pos: usize, after: usize, scope_end: usize) -> usize {
        let id = self.decls.len();
        // (a pattern's name has its value wherever the pattern is; a local may be in code that doesn't run)
        let deps = if kind == DeclKind::Bound { BTreeSet::new() } else { self.conditions() };
        let taken = self.by_name.get(name).map_or(0, Vec::len);
        let js = if taken > 0 || js_reserved(name) { format!("{}${}", name, id) } else { name.to_string() };
        self.decls.push(Decl {
            name: name.into(),
            kind,
            ty,
            after,
            scope_end,
            pos,
            deps,
            dynamic: matches!(kind, DeclKind::State | DeclKind::Runner),
            needed: false,
            writes: vec![],
            closure: None,
            changed_in_body: None,
            changed_later: false,
            init: None,
            js,
            context: None,
            live: None,
            runner: 0,
        });
        self.by_name.entry(name.into()).or_default().push(id);
        id
    }

    /// What `name` is at `pos`.
    pub fn resolve(&self, name: &str, pos: usize) -> Option<usize> {
        self.by_name.get(name)?.iter().rev().copied().find(|d| pos >= self.decls[*d].after && pos < self.decls[*d].scope_end)
    }

    pub fn reads(&self, e: &Expr) -> BTreeSet<usize> {
        let mut out = BTreeSet::new();
        each_name(e, &mut |n, pos| {
            if let Some(d) = self.resolve(n, pos) {
                out.insert(d);
            }
        });
        out
    }

    /// Whether the value of `e` can change in the browser.
    pub fn dynamic(&self, e: &Expr) -> bool {
        self.reads(e).iter().any(|d| self.decls[*d].dynamic) || has_handlers(e)
    }

    // --- the walk -----------------------------------------------------------------------------------------------------

    fn block(&mut self, b: &'a Block, body: bool) {
        self.block_at(b, body, body)
    }

    /// The expression at the end of the body, through `if`, `match` and blocks: each end is a return.
    fn tail(&mut self, e: &'a Expr) {
        match &e.kind {
            Kind::Paren(x) if !matches!(x.kind, Kind::Jsx(_)) => self.tail(x),
            Kind::Block(b) => self.block_at(b, false, true),
            Kind::Return(_) => self.expr(e),
            Kind::If(c, then, Some(o)) => {
                self.lets(c, then.span.end);
                let on = self.reads(c);
                self.ctl.push(on);
                self.block_at(then, false, true);
                self.tail(o);
                self.ctl.pop();
            }
            Kind::Match(subject, arms) => self.arms(subject, arms, true),
            _ => {
                self.expr(e);
                let on = self.conditions();
                self.rets.push((Some(e), e.span.start, on, self.loops > 0));
            }
        }
    }

    fn arms(&mut self, subject: &'a Expr, arms: &'a [Arm], tail: bool) {
        self.expr(subject);
        let t = self.ty(subject);
        let mut on = self.reads(subject);
        for a in arms {
            self.bind_from(&a.pat, &t, &on.clone(), a.pat.span.end, a.body.span.end);
            if let Some(g) = &a.guard {
                self.expr(g);
                on.extend(self.reads(g));
            }
            self.ctl.push(on.clone());
            if tail {
                self.tail(&a.body);
            } else {
                self.expr(&a.body);
            }
            self.ctl.pop();
        }
    }

    fn block_at(&mut self, b: &'a Block, body: bool, tail: bool) {
        let top = std::mem::replace(&mut self.top, body);
        let n = b.stmts.len();
        for (i, s) in b.stmts.iter().enumerate() {
            self.top = body;
            match &s.kind {
                StmtKind::Let(p, ty, value, other) => self.let_stmt(p, ty, value, other, s, b.span.end),
                StmtKind::Expr(e, semi) => {
                    self.top = false;
                    if tail && i + 1 == n && !semi {
                        self.tail(e);
                    } else {
                        self.expr(e);
                    }
                }
                StmtKind::Item(_) => {}
            }
        }
        self.top = top;
    }

    fn conditions(&self) -> BTreeSet<usize> {
        let mut on: BTreeSet<usize> = self.ctl.iter().flatten().copied().collect();
        on.extend(&self.barrier);
        on
    }

    /// The value a `let` gives: of a computed `state(first)`, the first value.
    pub fn value_of(&self, value: &'a Option<Expr>) -> Option<&'a Expr> {
        let e = value.as_ref()?;
        match &e.kind {
            Kind::Call(_, args) if self.computed.contains(&e.id) => args.first(),
            _ => Some(e),
        }
    }

    fn let_stmt(&mut self, p: &'a Pat, ty: &'a Option<String>, value: &'a Option<Expr>, other: &'a Option<Block>, s: &'a Stmt, end: usize) {
        let top = std::mem::replace(&mut self.top, false);
        let value = self.value_of(value);
        if let Some(e) = value {
            if let Some((hook, args)) = hook_of(e) {
                return self.hook(hook, args, p, ty, s, end, top, e);
            }
            self.expr(e);
        }
        let mut t = ty.as_deref().map_or(Ty::Unknown, |t| self.types.parse(t));
        if let (Ty::Unknown | Ty::Tuple(_) | Ty::List(_), Some(e)) = (&t, value) {
            let found = self.ty(e);
            if found != Ty::Unknown && (t == Ty::Unknown || matches!(&t, Ty::List(i) if **i == Ty::Unknown)) {
                t = found;
            }
        }
        if let Some(b) = other {
            let on = value.map_or(BTreeSet::new(), |e| self.reads(e));
            self.ctl.push(on);
            self.block(b, false);
            self.ctl.pop();
        }
        if let (Some(_), Some(e)) = (ty, value) {
            self.wanted.insert(e.id, t.clone());
        }
        let from = self.decls.len();
        self.bind(p, &t, s.span.start, s.span.end, end, DeclKind::Local);
        if let Some(e) = value {
            let deps = self.reads(e);
            let handlers = has_handlers(e);
            for d in &mut self.decls[from..] {
                d.deps.extend(&deps);
                d.dynamic |= handlers;
                d.writes.push(s.span.start);
            }
            if let PatKind::Bind(_, _, None) = &p.kind {
                self.decls[from].init = Some(e);
            }
            if let (Kind::Closure(..), PatKind::Bind(_, _, None)) = (&e.kind, &p.kind) {
                self.decls[from].kind = DeclKind::Closure;
                self.decls[from].closure = Some(e);
            }
        }
    }

    #[allow(clippy::too_many_arguments)]
    fn hook(&mut self, hook: &'static str, args: &'a [Expr], p: &'a Pat, ty: &'a Option<String>, s: &'a Stmt, end: usize, top: bool, e: &'a Expr) {
        let at = s.span.start;
        if !top {
            self.errors.push((at, "LYNRS003", format!("{}() must be at the top of the component, outside if, for and match", hook)));
        }
        if hook == "call" {
            self.call_hook(args, p, s, end, e);
            return;
        }
        let PatKind::Bind(name, _, None) = &p.kind else {
            self.errors.push((at, "LYNRS003", format!("{}() gives one value: let mut name = {}(...);", hook, hook)));
            return;
        };
        let first = args.first().and_then(|a| match &a.kind {
            Kind::Str(s) => Some(s.clone()),
            _ => None,
        });
        // (`live(format!("job:{id}"), ...)`: a channel of these, named when the page is made)
        let many = match args.first().map(|a| &a.kind) {
            Some(Kind::Macro(m, a)) if hook == "live" && m == "format" => match a.first().map(|a| &a.kind) {
                Some(Kind::Str(s)) => Some(format!("{}*", s.split('{').next().unwrap_or(""))),
                _ => None,
            },
            _ => None,
        };
        let named = many.as_ref().and(args.first());
        if let Some(a) = named {
            self.expr(a);
            if self.dynamic(a) {
                self.errors.push((a.span.start, "LYNRS015", "the channel of live() can't depend on state: the server names it once".into()));
            }
        }
        let first = first.or(many);
        let wants = if hook == "state" { 1 } else { 2 };
        // (`let mut theme: String = context("theme");`: the app's setup has the value)
        let given = hook == "context" && args.len() == 1 && first.is_some();
        if given && ty.is_none() {
            self.errors.push((e.span.start, "LYNRS003", format!("say the type of a context whose first value is the setup's: let mut {}: String = context(...);", name)));
            return;
        }
        if !given && args.len() != wants || (wants == 2 && first.is_none()) {
            let how = if wants == 1 { "state(first value)" } else if hook == "context" { "context(\"name\", first value)" } else { "live(\"channel\", load())" };
            self.errors.push((e.span.start, "LYNRS003", format!("write {}", how)));
            return;
        }
        let init = args.last().unwrap();
        self.expr(init);
        if let Some(d) = self.reads(init).into_iter().find(|d| self.decls[*d].kind == DeclKind::State) {
            let n = self.decls[d].name.clone();
            self.errors.push((init.span.start, "LYNRS003", format!("the first value of a state can't be read from another state (`{}`): the server gives it once", n)));
        }
        let mut t = ty.as_deref().map_or(Ty::Unknown, |t| self.types.parse(t));
        if t == Ty::Unknown {
            t = self.ty(init);
        }
        let id = self.add(name, DeclKind::State, t, at, s.span.end, end);
        match hook {
            "state" if top => self.states.push((e.id, id)),
            "context" => self.decls[id].context = first,
            "live" | "live_channel" => match &init.bare().kind {
                Kind::Call(f, a) if f.name().is_some_and(|n| self.types.fns.contains_key(n)) => {
                    self.decls[id].live = Some(Live { channel: first.unwrap(), named, f: f.name().unwrap().to_string(), args: a });
                }
                _ => self.errors.push((init.span.start, "LYNRS015", "the value of live() comes from a function of yours, which the browser calls again: live(\"channel\", load())".into())),
            },
            _ => {}
        }
    }

    fn call_hook(&mut self, args: &'a [Expr], p: &'a Pat, s: &'a Stmt, end: usize, e: &'a Expr) {
        let mut call = match Call::read(args) {
            Ok(c) => c,
            Err((at, message)) => return self.errors.push((at.max(e.span.start), "LYNRS003", message)),
        };
        for a in args {
            self.expr(a);
        }
        let one;
        let names = match &p.kind {
            PatKind::Tuple(ps) => ps.as_slice(),
            PatKind::Bind(..) => {
                one = std::slice::from_ref(p);
                one
            }
            _ => &[],
        };
        let rest = matches!(names.last().map(|p| &p.kind), Some(PatKind::Rest));
        if !matches!(p.kind, PatKind::Tuple(_)) || (!rest && names.len() != 8) || names.len() > 8 {
            self.errors.push((p.span.start, "LYNRS003", "call() gives (data, status, error, loading, run, progress, error_data, code): name those you need, `_` for one between them, and end with `..`".into()));
            return;
        }
        // What `data` is: the type given, what the function returns, or that of the first value
        let given = turbofish(self.src, e).map(|t| self.types.parse(t));
        let returned = call.passes_to().and_then(|(f, _)| self.types.fns.get(f)).map(|t| self.types.parse(t));
        let data = match call.option("initial") {
            Some(v) => given.unwrap_or_else(|| self.ty(&v[0])),
            None => Ty::Opt(Box::new(given.or(returned).unwrap_or(Ty::Json))),
        };
        for (i, p) in names.iter().enumerate() {
            let PatKind::Bind(n, _, None) = &p.kind else { continue };
            let ty = match i {
                0 => data.clone(),
                1 => Ty::Str,
                2 => Ty::Opt(Box::new(Ty::Str)),
                3 => Ty::Bool,
                4 => Ty::Unknown,
                6 => Ty::Opt(Box::new(Ty::Json)),
                _ => INT,
            };
            let kind = if i == 4 { DeclKind::Runner } else { DeclKind::State };
            let id = self.add(n, kind, ty, s.span.start, s.span.end, end);
            self.decls[id].runner = self.calls.len();
            call.slots.push((CALL_SLOTS[i], id));
        }
        self.calls.push(call);
    }

    /// Declares the names of a pattern.
    pub fn bind(&mut self, p: &'a Pat, t: &Ty, pos: usize, after: usize, end: usize, kind: DeclKind) {
        let said = p.ty.as_ref().map(|t| self.types.parse(t)).filter(|t| *t != Ty::Unknown);
        let t = said.as_ref().unwrap_or(t);
        match &p.kind {
            PatKind::Bind(n, _, sub) => {
                self.add(n, kind, t.clone(), pos, after, end);
                if let Some(s) = sub {
                    self.bind(s, t, pos, after, end, kind);
                }
            }
            PatKind::Ref(x) => self.bind(x, t, pos, after, end, kind),
            PatKind::Tuple(ps) => {
                for (i, x) in ps.iter().enumerate() {
                    let ty = match t {
                        Ty::Tuple(ts) => ts.get(i).cloned().unwrap_or(Ty::Unknown),
                        _ => Ty::Unknown,
                    };
                    self.bind(x, &ty, pos, after, end, kind);
                }
            }
            PatKind::TupleStruct(path, ps) => {
                let name = path.last().map_or("", String::as_str);
                let ty = match (name, t) {
                    ("Some", Ty::Opt(x)) | ("Ok", Ty::Result(x)) => (**x).clone(),
                    // (a server function's: its type is that of the value)
                    ("Ok", t) => t.clone(),
                    ("Err", _) => Ty::Str,
                    _ => Ty::Unknown,
                };
                for x in ps {
                    self.bind(x, &ty, pos, after, end, kind);
                }
            }
            PatKind::Slice(ps) => ps.iter().for_each(|x| self.bind(x, &t.item(), pos, after, end, kind)),
            PatKind::Struct(_, fs) => {
                for (n, x) in fs {
                    let ty = self.types.field(t, n);
                    self.bind(x, &ty, pos, after, end, kind);
                }
            }
            PatKind::Or(ps) => {
                if let Some(x) = ps.first() {
                    self.bind(x, t, pos, after, end, kind)
                }
            }
            _ => {}
        }
    }

    /// Names that get their value from `from`.
    fn bind_from(&mut self, p: &'a Pat, t: &Ty, from: &BTreeSet<usize>, after: usize, end: usize) {
        let first = self.decls.len();
        self.bind(p, t, p.span.start, after, end, DeclKind::Bound);
        for d in &mut self.decls[first..] {
            d.deps.extend(from);
        }
    }

    /// A `context()`, `live()` or `call()` variable gets its value from elsewhere: the body can't compute it.
    fn refuse_in_body(&mut self, target: &Expr, pos: usize) {
        let Some(d) = root_name(target).and_then(|(n, at)| self.resolve(n, at)) else { return };
        if self.later == 0 && self.decls[d].kind == DeclKind::State && !self.states.iter().any(|s| s.1 == d) {
            self.errors.push((pos, "LYNRS012", only_in_handlers(&self.decls[d].name)));
        }
    }

    /// The variable is given another value at `pos`.
    fn changes(&mut self, d: usize, pos: usize) {
        let decl = &mut self.decls[d];
        if self.later > 0 {
            decl.changed_later = true;
        } else {
            decl.changed_in_body.get_or_insert(pos);
        }
    }

    fn write(&mut self, target: &Expr, deps: BTreeSet<usize>, pos: usize) {
        if let Kind::Tuple(es) | Kind::Array(es) = &target.kind {
            // (a, b) = (b, a)
            return es.iter().for_each(|e| self.write(e, deps.clone(), pos));
        }
        let Some((n, at)) = root_name(target) else { return };
        let Some(d) = self.resolve(n, at) else { return };
        let on = self.conditions();
        self.changes(d, pos);
        let decl = &mut self.decls[d];
        decl.writes.push(pos);
        decl.deps.extend(deps);
        decl.deps.extend(on);
        decl.deps.remove(&d);
    }

    /// Declares the names of `let` patterns in a condition; they are known from there to `end`.
    fn lets(&mut self, c: &'a Expr, end: usize) {
        match &c.kind {
            Kind::Binary("&&", a, b) => {
                self.lets(a, end);
                self.lets(b, end);
            }
            Kind::Paren(x) => self.lets(x, end),
            Kind::Let(p, v) => {
                self.expr(v);
                let t = self.ty(v);
                let from = self.reads(v);
                self.bind_from(p, &t, &from, c.span.end, end);
            }
            _ => self.expr(c),
        }
    }

    fn expr(&mut self, e: &'a Expr) {
        match &e.kind {
            Kind::If(c, then, other) => {
                self.lets(c, then.span.end);
                let on = self.reads(c);
                self.ctl.push(on);
                self.block(then, false);
                if let Some(o) = other {
                    self.expr(o);
                }
                self.ctl.pop();
            }
            Kind::Match(subject, arms) => self.arms(subject, arms, false),
            Kind::Matches(x, p, g) => {
                self.expr(x);
                let t = self.ty(x);
                let from = self.reads(x);
                self.bind_from(p, &t, &from, p.span.end, e.span.end);
                if let Some(g) = g {
                    self.expr(g);
                }
            }
            Kind::While(c, b) => {
                self.lets(c, b.span.end);
                let mut on = self.reads(c);
                on.extend(self.jumps(b));
                self.ctl.push(on);
                self.loops += 1;
                self.block(b, false);
                self.loops -= 1;
                self.ctl.pop();
            }
            Kind::Loop(b) => {
                let on = self.jumps(b);
                self.ctl.push(on);
                self.loops += 1;
                self.block(b, false);
                self.loops -= 1;
                self.ctl.pop();
            }
            Kind::For(p, it, b) => {
                self.expr(it);
                let t = self.ty(it).item();
                let mut on = self.reads(it);
                self.bind_from(p, &t, &on, b.span.start, b.span.end);
                on.extend(self.jumps(b));
                self.ctl.push(on);
                self.loops += 1;
                self.block(b, false);
                self.loops -= 1;
                self.ctl.pop();
            }
            Kind::Closure(ps, body) => {
                for p in ps {
                    self.bind_from(p, &Ty::Unknown, &BTreeSet::new(), p.span.end, e.span.end);
                }
                self.later += 1; // (those that a call runs at once are in `arg`)
                self.closure_body(body);
                self.later -= 1;
            }
            Kind::Ref(true, x) => {
                self.expr(x);
                if let Some(d) = root_name(x).and_then(|(n, at)| self.resolve(n, at)) {
                    self.changes(d, e.span.start);
                }
            }
            Kind::Block(b) => self.block(b, false),
            Kind::Method(recv, name, _, args) => {
                self.expr(recv);
                let rt = self.ty(recv);
                for a in args {
                    self.arg(a, &rt, name, recv);
                }
                if let ("push", [a]) = (name.as_str(), args.as_slice()) {
                    // (`Vec::new()`: what is put in it says what it holds)
                    if rt == Ty::List(Box::new(Ty::Unknown)) {
                        let t = self.ty(a);
                        if let Some(d) = root_name(recv).filter(|_| recv.name().is_some()).and_then(|(n, at)| self.resolve(n, at)) {
                            self.decls[d].ty = Ty::List(Box::new(t));
                        }
                    }
                }
                if name == "toggle" {
                    // (the browser's `!x`)
                    if let Some(d) = root_name(recv).and_then(|(n, at)| self.resolve(n, at)) {
                        self.changes(d, e.span.start);
                    }
                }
                if STATE_CHANGES.contains(&name.as_str()) {
                    self.refuse_in_body(recv, e.span.start);
                }
                if CHANGES.contains(&name.as_str()) {
                    let mut deps = BTreeSet::new();
                    args.iter().for_each(|a| deps.extend(self.reads(a)));
                    if let Some((n, at)) = root_name(recv) {
                        if self.resolve(n, at).is_some_and(|d| self.decls[d].kind != DeclKind::Param && !is_opt_take(&rt, name)) {
                            self.write(recv, deps, e.span.start);
                        }
                    }
                }
            }
            Kind::Call(f, args) => {
                self.expr(f);
                let name = f.name().unwrap_or("").to_string();
                for (i, a) in args.iter().enumerate() {
                    if i > 0 {
                        let t = self.ty(&args[0]);
                        self.arg(a, &t, &name, &args[0]);
                    } else {
                        self.arg(a, &Ty::Unknown, &name, f);
                    }
                }
                for a in args {
                    if let Kind::Ref(true, x) = &a.kind {
                        let mut deps = BTreeSet::new();
                        args.iter().for_each(|a| deps.extend(self.reads(a)));
                        self.write(x, deps, e.span.start);
                    }
                }
            }
            Kind::Assign(_, target, v) => {
                let t = self.ty(target);
                if t != Ty::Unknown {
                    self.wanted.insert(v.id, t);
                }
                self.expr(v);
                self.expr(target);
                let deps = self.reads(v);
                self.refuse_in_body(target, e.span.start);
                self.write(target, deps, e.span.start);
            }
            Kind::Return(v) => {
                if let Some(v) = v {
                    self.expr(v);
                }
                if self.closures == 0 {
                    let on = self.conditions();
                    self.barrier.extend(&on);
                    self.rets.push((v.as_deref(), e.span.start, on, self.loops > 0));
                }
            }
            Kind::Try(v) => {
                self.expr(v);
                if self.closures == 0 {
                    let mut on = self.conditions();
                    on.extend(self.reads(v));
                    self.barrier.extend(&on);
                }
            }
            Kind::Jsx(el) => self.element(el),
            _ => e.children(&mut |c| self.expr(c)),
        }
    }

    fn closure_body(&mut self, body: &'a Expr) {
        self.closures += 1;
        let loops = std::mem::take(&mut self.loops);
        self.expr(body);
        self.loops = loops;
        self.closures -= 1;
    }

    /// An argument: the parameters of a closure get their types from what it is given to.
    fn arg(&mut self, a: &'a Expr, of: &Ty, method: &str, recv: &'a Expr) {
        let Kind::Closure(ps, body) = &a.bare().kind else { return self.expr(a) };
        let from = self.reads(recv);
        let item = match of {
            Ty::Result(t) if method != "map_err" => (**t).clone(),
            Ty::Map(t) => Ty::Tuple(vec![Ty::Str, (**t).clone()]),
            _ => of.item(),
        };
        let end = a.bare().span.end;
        for (i, p) in ps.iter().enumerate() {
            let t = match (method, i) {
                ("fold", 0) => Ty::Unknown,
                ("map" | "filter", 1) if !matches!(of, Ty::Iter(_)) => Ty::Int(true, 64),
                _ => item.clone(),
            };
            self.bind_from(p, &t, &from, p.span.end, end);
        }
        self.closure_body(body);
    }

    fn element(&mut self, el: &'a Element) {
        for a in &el.attrs {
            let AttrValue::Expr(e) = &a.value else { continue };
            match &e.kind {
                Kind::Closure(ps, body) if a.is_event() => {
                    for p in ps {
                        let first = self.decls.len();
                        self.bind(p, &Ty::Event, p.span.start, p.span.end, e.span.end, DeclKind::Bound);
                        for d in &mut self.decls[first..] {
                            d.dynamic = true;
                        }
                    }
                    self.later += 1;
                    self.closure_body(body);
                    self.later -= 1;
                }
                _ => self.expr(e),
            }
        }
        for c in &el.children {
            match c {
                Child::Expr(e) => self.expr(e),
                Child::Element(x) => self.element(x),
                Child::Text(..) => {}
            }
        }
    }

    /// What the conditions around the `break`, `continue` and `return` of a loop read.
    fn jumps(&self, b: &Block) -> BTreeSet<usize> {
        let mut out = BTreeSet::new();
        fn go(s: &Scope, e: &Expr, out: &mut BTreeSet<usize>) {
            let jump = |e: &Expr| e.any(&mut |x| matches!(x.kind, Kind::Break(_) | Kind::Continue | Kind::Return(_)));
            match &e.kind {
                Kind::If(c, _, _) if jump(e) => out.extend(s.reads(c)),
                Kind::Match(c, arms) if jump(e) => {
                    out.extend(s.reads(c));
                    arms.iter().filter_map(|a| a.guard.as_ref()).for_each(|g| out.extend(s.reads(g)));
                }
                _ => {}
            }
            e.children(&mut |c| go(s, c, out));
        }
        b.exprs(&mut |e| go(self, e, &mut out));
        out
    }

    /// Follows the dependencies: what depends on state, through any number of locals.
    fn settle(&mut self) {
        loop {
            let mut again = false;
            for i in 0..self.decls.len() {
                if !self.decls[i].dynamic && self.decls[i].deps.iter().any(|d| self.decls[*d].dynamic) {
                    self.decls[i].dynamic = true;
                    again = true;
                }
            }
            if !again {
                break;
            }
        }
    }

    /// Marks the locals browser code reads, starting from `roots`.
    pub fn need(&mut self, roots: BTreeSet<usize>) {
        let mut todo: Vec<usize> = roots.into_iter().collect();
        while let Some(d) = todo.pop() {
            if self.decls[d].needed || !self.decls[d].dynamic {
                continue;
            }
            self.decls[d].needed = true;
            todo.extend(self.decls[d].deps.iter().copied());
        }
    }

    // --- types --------------------------------------------------------------------------------------------------------

    pub fn ty(&self, e: &Expr) -> Ty {
        match &e.kind {
            Kind::Int(_) => INT,
            Kind::Float(_) => Ty::Float,
            Kind::Str(_) => Ty::Str,
            Kind::Char(_) => Ty::Char,
            Kind::Bool(_) | Kind::Matches(..) | Kind::Let(..) => Ty::Bool,
            Kind::Jsx(_) => Ty::Node,
            Kind::Paren(x) | Kind::Ref(_, x) | Kind::Unary("*" | "-", x) => self.ty(x),
            Kind::Unary(_, x) => self.ty(x),
            Kind::Cast(_, t) => self.types.parse(t),
            Kind::Range(..) => Ty::Iter(Box::new(INT)),
            Kind::Binary(op, a, b) => match *op {
                "==" | "!=" | "<" | ">" | "<=" | ">=" | "&&" | "||" => Ty::Bool,
                _ => match (self.ty(a), self.ty(b)) {
                    (Ty::Unknown, Ty::Float) | (Ty::Float, _) => Ty::Float,
                    (Ty::Str, _) => Ty::Str,
                    (INT, t @ Ty::Int(..)) if matches!(a.bare().kind, Kind::Int(_)) => t,
                    (Ty::Unknown, t) if matches!(b.bare().kind, Kind::Int(_)) && matches!(t, Ty::Int(..)) => INT,
                    (t, _) => t,
                },
            },
            Kind::If(_, then, other) => match self.tail_ty(then) {
                Ty::Unknown => other.as_ref().map_or(Ty::Unknown, |o| self.ty(o)),
                Ty::Opt(t) if *t == Ty::Unknown => other.as_ref().map_or(Ty::Unknown, |o| self.ty(o)),
                t => t,
            },
            Kind::Block(b) => self.tail_ty(b),
            Kind::Ternary(_, a, b) => match self.ty(a) {
                Ty::Unknown => self.ty(b),
                t => t,
            },
            Kind::Match(_, arms) => arms.iter().map(|a| self.ty(&a.body)).find(|t| *t != Ty::Unknown && *t != Ty::Opt(Box::new(Ty::Unknown))).unwrap_or(Ty::Unknown),
            Kind::Tuple(es) if es.is_empty() => Ty::Unit,
            Kind::Tuple(es) => Ty::Tuple(es.iter().map(|e| self.ty(e)).collect()),
            Kind::Array(es) => Ty::List(Box::new(es.first().map_or(Ty::Unknown, |e| self.ty(e)))),
            Kind::Repeat(x, _) => Ty::List(Box::new(self.ty(x))),
            Kind::Macro(n, _) if n == "format" || n == "cx" => Ty::Str,
            Kind::Struct(p, ..) => self.types.parse(p.last().map_or("", String::as_str)),
            Kind::Field(x, n) => match self.ty(x) {
                Ty::Event if n == "target" || n == "currentTarget" => Ty::Event,
                t => self.types.field(&t, n),
            },
            Kind::Index(x, i) => match (self.ty(x), &i.kind) {
                (Ty::Str, _) => Ty::Str,
                (t @ Ty::List(_), Kind::Range(..)) => t,
                (Ty::List(t), _) | (Ty::Map(t), _) => *t,
                (Ty::Json, _) => Ty::Json,
                (Ty::Event, _) => Ty::Event,
                _ => Ty::Unknown,
            },
            Kind::Path(p) => {
                if p.len() > 1 {
                    if self.types.enums.contains_key(&p[p.len() - 2]) {
                        return Ty::Enum(p[p.len() - 2].clone());
                    }
                    return match (p[p.len() - 2].as_str(), p[p.len() - 1].as_str()) {
                        (t, "MAX" | "MIN" | "PI" | "E" | "EPSILON" | "INFINITY") => match t {
                            "consts" => Ty::Float,
                            t => self.types.parse(t),
                        },
                        _ => Ty::Unknown,
                    };
                }
                match self.resolve(&p[0], e.span.start) {
                    Some(d) => self.decls[d].ty.clone(),
                    None if p[0] == "None" => Ty::Opt(Box::new(Ty::Unknown)),
                    None if matches!(p[0].as_str(), "window" | "document") => Ty::Event,
                    None => self.types.consts.get(&p[0]).map_or(Ty::Unknown, |t| self.types.parse(t)),
                }
            }
            Kind::Call(f, args) => self.call_ty(f, args),
            Kind::Method(x, name, types, args) => self.method_ty(x, name, types.as_deref(), args),
            Kind::Try(x) => match self.ty(x) {
                Ty::Opt(t) | Ty::Result(t) => *t,
                _ => Ty::Unknown,
            },
            _ => Ty::Unknown,
        }
    }

    fn tail_ty(&self, b: &Block) -> Ty {
        match b.stmts.last() {
            Some(Stmt { kind: StmtKind::Expr(e, false), .. }) => self.ty(e),
            _ => Ty::Unknown,
        }
    }

    fn call_ty(&self, f: &Expr, args: &[Expr]) -> Ty {
        let Kind::Path(p) = &f.kind else { return Ty::Unknown };
        let name = p.last().map_or("", String::as_str);
        if p.len() == 1 {
            if let Some(d) = self.resolve(name, f.span.start) {
                if self.decls[d].kind == DeclKind::Runner {
                    let data = self.calls.get(self.decls[d].runner).and_then(|c| c.slots.iter().find(|s| s.0 == "data"));
                    return match data.map(|s| self.decls[s.1].ty.clone()) {
                        Some(t @ Ty::Opt(_)) => t,
                        Some(t) => Ty::Opt(Box::new(t)),
                        None => Ty::Opt(Box::new(Ty::Unknown)),
                    };
                }
                return match self.decls[d].closure.map(|c| &c.kind) {
                    Some(Kind::Closure(_, body)) => self.ty(body),
                    _ => Ty::Unknown,
                };
            }
            if let Some(t) = self.types.fns.get(name) {
                return self.types.parse(t);
            }
        }
        let first = || args.first().map_or(Ty::Unknown, |a| self.ty(a));
        match name {
            "empty" | "text" if p.len() > 1 && p[p.len() - 2] == "Node" => Ty::Node,
            "Some" => Ty::Opt(Box::new(first())),
            "Ok" => Ty::Result(Box::new(first())),
            "max" | "min" => first(),
            "len" | "parse_int" => INT,
            "parse_float" => Ty::Float,
            "number_format" | "ucfirst" | "url_encode" | "cx" => Ty::Str,
            "is_allowed" | "confirm" => Ty::Bool,
            "filter" => Ty::List(Box::new(first().item())),
            "map" => Ty::List(Box::new(args.get(1).map_or(Ty::Unknown, |c| self.closure_ty(c)))),
            "from" | "new" if p.len() > 1 && p[p.len() - 2] == "String" => Ty::Str,
            "new" if p.len() > 1 && p[p.len() - 2] == "Vec" => Ty::List(Box::new(Ty::Unknown)),
            "path" if p.len() > 1 && p[p.len() - 2] == "Page" => Ty::Str,
            "query" if p.len() > 1 && p[p.len() - 2] == "Page" => match args.get(1).map_or(Ty::Unknown, |a| self.ty(a)) {
                t @ (Ty::Int(..) | Ty::Float | Ty::Bool) => t,
                _ => Ty::Str,
            },
            _ => Ty::Unknown,
        }
    }

    pub fn closure_ty(&self, c: &Expr) -> Ty {
        match &c.bare().kind {
            Kind::Closure(_, body) => self.ty(body),
            Kind::Path(p) if p.last().is_some_and(|n| n == "to_string") => Ty::Str,
            _ => Ty::Unknown,
        }
    }

    fn method_ty(&self, x: &Expr, name: &str, types: Option<&str>, args: &[Expr]) -> Ty {
        let t = self.ty(x);
        let b = Box::new;
        let item = || t.item();
        let closure = || args.first().map_or(Ty::Unknown, |c| self.closure_ty(c));
        if t == Ty::Event {
            return match name {
                "len" => Ty::Int(true, 64),
                "is_empty" => Ty::Bool,
                "first" | "get" => Ty::Opt(b(Ty::Event)),
                "get_data" | "getData" => Ty::Str,
                _ => Ty::Event,
            };
        }
        match name {
            "clone" | "to_owned" | "as_ref" | "as_deref" | "as_mut" | "by_ref" | "borrow" | "as_slice" | "to_vec" => t,
            "into" => if t == Ty::Str { Ty::Str } else { Ty::Unknown },
            "to_string" | "to_uppercase" | "to_lowercase" | "to_ascii_uppercase" | "to_ascii_lowercase" | "trim"
            | "trim_start" | "trim_end" | "replace" | "repeat" | "as_str" | "join" | "concat" if t != Ty::Json => Ty::Str,
            "len" | "count" | "capacity" => Ty::Int(true, 64),
            "position" => Ty::Opt(b(Ty::Int(true, 64))),
            "is_empty" | "is_some" | "is_none" | "is_ok" | "is_err" | "contains" | "starts_with" | "ends_with" | "any"
            | "all" | "contains_key" | "is_some_and" | "is_none_or" | "is_nan" | "is_positive" | "is_negative"
            | "eq_ignore_ascii_case" | "is_alphabetic" | "is_numeric" | "is_ascii_digit" => Ty::Bool,
            "split" | "lines" | "split_whitespace" => Ty::Iter(b(Ty::Str)),
            "chars" => Ty::Iter(b(Ty::Char)),
            "iter" | "into_iter" | "iter_mut" | "filter" | "take" | "skip" | "rev" | "cloned" | "copied" | "step_by"
            | "take_while" | "skip_while" | "chain" | "peekable" | "inspect"
                if !matches!(t, Ty::Opt(_) | Ty::Map(_)) => Ty::Iter(b(item())),
            "filter" | "cloned" | "copied" | "take" | "or" | "or_else" => t,
            "iter" | "into_iter" => Ty::Iter(b(match &t {
                Ty::Map(v) => Ty::Tuple(vec![Ty::Str, (**v).clone()]),
                _ => item(),
            })),
            "keys" => Ty::Iter(b(Ty::Str)),
            "values" => Ty::Iter(b(match t {
                Ty::Map(v) => *v,
                _ => Ty::Unknown,
            })),
            "enumerate" => Ty::Iter(b(Ty::Tuple(vec![Ty::Int(true, 64), item()]))),
            "zip" => Ty::Iter(b(Ty::Tuple(vec![item(), args.first().map_or(Ty::Unknown, |a| self.ty(a).item())]))),
            "map" => match t {
                Ty::Opt(_) => Ty::Opt(b(closure())),
                Ty::Result(_) => Ty::Result(b(closure())),
                Ty::Iter(_) => Ty::Iter(b(closure())),
                _ => Ty::Unknown,
            },
            "and_then" => closure(),
            "filter_map" | "flat_map" => Ty::Iter(b(closure().item())),
            "collect" => match types.map(|t| self.types.parse(t)) {
                Some(Ty::List(i)) if *i == Ty::Unknown => Ty::List(b(item())),
                Some(t) => t,
                None => Ty::List(b(item())),
            },
            "find" | "first" | "last" | "nth" | "next" | "get" | "min" | "max" | "min_by_key" | "max_by_key" if matches!(t, Ty::Iter(_) | Ty::List(_)) => Ty::Opt(b(item())),
            "get" => match t {
                Ty::Map(v) => Ty::Opt(v),
                Ty::Json => Ty::Opt(b(Ty::Json)),
                _ => Ty::Opt(b(Ty::Unknown)),
            },
            "find" => Ty::Opt(b(Ty::Int(true, 64))),
            "sum" | "product" => match types {
                Some(s) => self.types.parse(s),
                None => item(),
            },
            "unwrap" | "expect" | "unwrap_or" | "unwrap_or_default" | "unwrap_or_else" => match t {
                Ty::Opt(i) | Ty::Result(i) if *i != Ty::Unknown => *i,
                _ => args.first().map_or(Ty::Unknown, |a| self.ty(a)),
            },
            "ok" => match t {
                Ty::Result(i) => Ty::Opt(i),
                _ => Ty::Unknown,
            },
            "parse" => Ty::Result(b(types.map_or(Ty::Unknown, |t| self.types.parse(t)))),
            "fold" | "map_or" => args.first().map_or(Ty::Unknown, |a| self.ty(a)),
            "abs" | "pow" | "clamp" | "signum" | "floor" | "ceil" | "round" | "trunc" | "sqrt" | "powi" | "powf"
            | "saturating_sub" | "saturating_add" | "saturating_mul" | "min" | "max" | "rem_euclid" | "wrapping_add"
            | "wrapping_sub" | "abs_diff" | "div_ceil" | "fract" => t,
            "as_i64" => Ty::Opt(b(INT)),
            "as_f64" => Ty::Opt(b(Ty::Float)),
            "as_bool" => Ty::Opt(b(Ty::Bool)),
            "as_str" => Ty::Opt(b(Ty::Str)),
            "as_array" => Ty::Opt(b(Ty::List(b(Ty::Json)))),
            _ => Ty::Unknown,
        }
    }
}

fn is_opt_take(t: &Ty, name: &str) -> bool {
    // `iter.take(3)` and `text.replace(a, b)` change nothing
    (name == "take" && !matches!(t, Ty::Opt(_))) || (name == "replace" && !matches!(t, Ty::Opt(_)))
}

/// `state(...)`, `lyn::context(...)`: the hook and its arguments.
pub fn hook_of(e: &Expr) -> Option<(&'static str, &[Expr])> {
    let Kind::Call(f, args) = &e.kind else { return None };
    let Kind::Path(p) = &f.kind else { return None };
    if p.len() > 2 || (p.len() == 2 && p[0] != "lyn") {
        return None;
    }
    HOOKS.iter().find(|h| p.last().is_some_and(|n| n == *h)).map(|h| (*h, args.as_slice()))
}

fn js_reserved(n: &str) -> bool {
    n.starts_with("__")
        || matches!(
            n,
            "arguments" | "eval" | "await" | "break" | "case" | "catch" | "class" | "const" | "continue" | "debugger"
                | "default" | "delete" | "do" | "else" | "enum" | "export" | "extends" | "false" | "finally" | "for"
                | "function" | "if" | "implements" | "import" | "in" | "instanceof" | "interface" | "let" | "new"
                | "null" | "package" | "private" | "protected" | "public" | "return" | "static" | "super" | "switch"
                | "this" | "throw" | "true" | "try" | "typeof" | "var" | "void" | "while" | "with" | "yield"
                | "undefined" | "NaN" | "Infinity" | "window" | "document" | "String" | "Math" | "Array" | "Object"
        )
}
