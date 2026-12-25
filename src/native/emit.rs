//! The browser's side of a component: the JavaScript of its handlers and of everything that depends on state, and what
//! the page has to bring for it.
//!
//! The server runs the component's body as it is. The browser gets a translation of the part that depends on state:
//! `__derived` computes the locals again, statement by statement, so `if`, `match` and loops do what they say. What the
//! body reads that doesn't depend on state is computed by the server, once: `__p.v3` is such a value, `__p.c2` the
//! answer to such a condition. `flow.rs` says which of them go to which visitor.

use std::collections::{BTreeMap, BTreeSet, HashMap, HashSet};
use std::rc::Rc;

use super::ast::*;
use super::bdd::{F, FALSE, TRUE};
use super::flow::{Facts, Read, Sym, What};
use super::items::Func;
use super::parse::{is_ident_byte, skip_literal, skip_trivia};
use super::scope::{each_name, has_handlers, hook_of, root_name, DeclKind, Live, Scope};
use super::ty::{Ty, Types};
use crate::runtime::FeatureFlags;

/// What only a handler can do, in the browser.
const BROWSER: &[&str] = &["navigate", "load_page", "push_url", "replace_url", "alert", "confirm"];

/// What the compiler knows of the project's functions.
#[derive(Debug, Clone, Default)]
pub struct Known {
    pub types: Types,
    pub comps: HashMap<String, Comp>,
    /// The parameters of each function that isn't a component, without the request
    pub fns: HashMap<String, Vec<String>>,
    /// Functions that return a `Result`
    pub results: HashSet<String>,
    /// Functions with `#[admin]`: only the Admin Console calls them
    pub admin: HashSet<String>,
    /// Which parameters of each function are the request
    pub requests: HashMap<String, Vec<usize>>,
}

#[derive(Debug, Clone)]
pub struct Comp {
    pub params: Vec<(String, String)>,
    /// It has state or handlers, or passes its children on: markup given to it can't change from outside
    pub closed: bool,
    pub file: usize,
}

#[derive(Debug, Clone)]
pub struct Problem {
    pub at: usize,
    pub code: &'static str,
    pub message: String,
}

/// What the Rust of the component needs beside its source (see `gen.rs`).
#[derive(Debug, Default)]
pub struct Plan {
    pub island: bool,
    /// Code before the byte at each place, in this order; with the place in the source of what it computes
    pub inserts: BTreeMap<usize, Vec<(String, Option<usize>)>>,
    /// The number of an element (by its place), of a text or a block (by its expression)
    pub elements: HashMap<usize, usize>,
    pub texts: HashMap<u32, usize>,
    pub blocks: HashMap<u32, usize>,
    /// Conditions the server asks once
    pub asked: HashMap<u32, usize>,
    /// Statements only the browser runs
    pub dropped: Vec<Span>,
    /// What goes with the page, and when
    pub send: String,
}

#[derive(Debug, Default)]
pub struct Output {
    pub plan: Plan,
    pub js: String,
    pub helpers: BTreeSet<String>,
    pub rpcs: BTreeSet<String>,
    /// Each with the function that loads what it tells about
    pub channels: BTreeSet<(String, String)>,
    pub features: FeatureFlags,
    pub problems: Vec<Problem>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Mode {
    /// Computes the locals: each return gives those it can see
    Derived,
    /// Gives the markup
    Render,
    /// Gives the page's title, head or redirect
    Page(&'static str),
}

/// What the branches of a statement end with.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum End {
    Nothing,
    /// The value of a closure or a block
    Value,
    /// What the component returns
    Return,
}

struct Wrap {
    subject: String,
    pat: String,
    from: usize,
    to: usize,
}

struct Value {
    /// Evaluating it may panic where the component wouldn't have come to it
    risky: bool,
    need: Need,
}

/// How much of a server value browser code reads: a page that shows the names of its users has no need of the rest of
/// them.
#[derive(Debug, Clone, Default)]
struct Need {
    all: bool,
    fields: BTreeMap<String, Need>,
}

impl Need {
    /// `name*,tags()`: all of `name`, and that `tags` is there. See `lyn::rt::pick`.
    fn write(&self) -> String {
        if self.all {
            return "*".into();
        }
        let l: Vec<String> = self.fields.iter().map(|(n, x)| if x.all { format!("{}*", n) } else { format!("{}({})", n, x.write()) }).collect();
        l.join(",")
    }
}

/// Which part of a server value something is: the items of a list are parts like the list itself.
#[derive(Debug, Clone)]
struct Origin {
    value: usize,
    path: Vec<String>,
    /// `(index, item)`, of `enumerate()`
    pair: bool,
}

struct Op {
    point: usize,
    /// A condition (its variable) or a value
    cond: bool,
    k: usize,
    when: F,
    text: String,
    /// Where it is in the source
    at: usize,
    /// A condition that may panic where the component wouldn't have come to it
    risky: bool,
}

pub struct Emitter<'a> {
    src: &'a str,
    known: &'a Known,
    sc: Scope<'a>,
    facts: Facts,
    /// The formula of being here
    pc: F,
    /// The server came to this statement, whatever the state
    certain: bool,
    /// Where the server computes what is read here: before this statement
    point: usize,
    barrier: bool,
    env: HashMap<usize, (usize, Rc<Sym>)>,
    owners: Vec<Option<usize>>,
    mode: Mode,
    /// In code that runs when something happens
    handler: bool,
    /// In a closure that a list calls for each of its items: for none, when it is empty
    each: bool,
    /// In statements inside an expression or a handler: all of them are the browser's
    inline: bool,
    /// The locals are in scope (else `__derived` gives them)
    in_body: bool,
    awaits: bool,
    temps: Vec<String>,
    used: BTreeSet<usize>,
    body_decls: HashSet<usize>,
    wraps: Vec<Wrap>,
    values: Vec<Value>,
    /// The locals that are parts of a server value
    origins: HashMap<usize, Origin>,
    /// The next value is taken apart by who asks for it, so it isn't needed whole; `from` says what it is a part of
    apart: bool,
    from: Option<Origin>,
    value_keys: HashMap<String, usize>,
    ops: Vec<Op>,
    async_closures: HashSet<usize>,
    acting_closures: HashSet<usize>,
    dynamic_returns: bool,
    page_kinds: BTreeSet<&'static str>,
    events: Vec<String>,
    texts: Vec<String>,
    attrs: Vec<String>,
    blocks: Vec<(usize, String)>,
    calls: Vec<String>,
    n_el: usize,
    n_text: usize,
    n_block: usize,
    root_block: Option<usize>,
    guards: BTreeSet<Vec<usize>>,
    said: HashSet<(usize, String)>,
    out: Output,
}

/// Rust on one line, without comments.
pub fn one_line(src: &str) -> String {
    let b = src.as_bytes();
    let mut out = String::new();
    let mut i = 0;
    while i < b.len() {
        let t = skip_trivia(b, i);
        if t > i {
            out.push(' ');
            i = t;
            continue;
        }
        let word = i > 0 && is_ident_byte(b[i - 1]);
        if matches!(b[i], b'"' | b'\'') || (!word && matches!(b[i], b'r' | b'b' | b'c')) {
            if let Some(e) = skip_literal(b, i) {
                if b[i] == b'"' {
                    out.push_str(&src[i..e].replace("\\\n", "\\n\\\n").replace('\n', "\\n").replace("\\n\\\\n", ""));
                } else {
                    out.push_str(&src[i..e]);
                }
                i = e;
                continue;
            }
        }
        let c = src[i..].chars().next().unwrap();
        out.push(c);
        i += c.len_utf8();
    }
    out.trim().to_string()
}

pub fn js_str(s: &str) -> String {
    let mut out = String::new();
    crate::json::write_json_str(&mut out, s, true);
    out
}

fn diverges(b: &Block) -> bool {
    fn e(x: &Expr) -> bool {
        match &x.kind {
            Kind::Return(_) | Kind::Break(_) | Kind::Continue => true,
            Kind::Macro(n, _) => matches!(n.as_str(), "panic" | "unreachable" | "todo" | "unimplemented"),
            Kind::Block(b) => diverges(b),
            Kind::If(_, a, Some(o)) => diverges(a) && e(o),
            Kind::Match(_, arms) => !arms.is_empty() && arms.iter().all(|a| e(&a.body)),
            Kind::Paren(x) => e(x),
            _ => false,
        }
    }
    b.stmts.iter().any(|s| matches!(&s.kind, StmtKind::Expr(x, _) if e(x)))
}

fn has_return(e: &Expr) -> bool {
    match &e.kind {
        Kind::Return(_) => true,
        Kind::Closure(..) => false,
        _ => {
            let mut found = false;
            e.children(&mut |c| found = found || has_return(c));
            found
        }
    }
}

/// `break` and `continue` of a loop around `e`
fn jumps(e: &Expr) -> bool {
    match &e.kind {
        Kind::Break(_) | Kind::Continue => true,
        Kind::Closure(..) | Kind::For(..) | Kind::While(..) | Kind::Loop(_) => false,
        _ => {
            let mut found = false;
            e.children(&mut |c| found = found || jumps(c));
            found
        }
    }
}

/// `Page::title(x)`: "title" and x
pub fn page_call(e: &Expr) -> Option<(&'static str, &[Expr])> {
    let Kind::Call(f, args) = &e.kind else { return None };
    let Kind::Path(p) = &f.kind else { return None };
    if p.len() < 2 || p[p.len() - 2] != "Page" {
        return None;
    }
    ["title", "head", "redirect"].iter().find(|k| p[p.len() - 1] == **k).map(|k| (*k, args.as_slice()))
}

/// A named argument of `format!`
fn named_args(args: &[Expr]) -> (Vec<&Expr>, Vec<(&str, &Expr)>) {
    let (mut list, mut named) = (vec![], vec![]);
    for a in args {
        match &a.kind {
            Kind::Assign("=", n, v) if n.name().is_some() => named.push((n.name().unwrap(), &**v)),
            _ => list.push(a),
        }
    }
    (list, named)
}

pub fn compile<'a>(src: &'a str, func: &'a Func, known: &'a Known) -> Output {
    let sc = Scope::new(&known.types, func, src);
    let mut em = Emitter {
        src,
        known,
        sc,
        facts: Facts::new(),
        pc: TRUE,
        certain: true,
        point: func.body.start,
        barrier: false,
        env: HashMap::new(),
        owners: vec![None],
        mode: Mode::Derived,
        handler: false,
        each: false,
        inline: false,
        in_body: false,
        awaits: false,
        temps: vec![],
        used: BTreeSet::new(),
        body_decls: HashSet::new(),
        wraps: vec![],
        values: vec![],
        origins: HashMap::new(),
        apart: false,
        from: None,
        value_keys: HashMap::new(),
        ops: vec![],
        async_closures: HashSet::new(),
        acting_closures: HashSet::new(),
        dynamic_returns: false,
        page_kinds: BTreeSet::new(),
        events: vec![],
        texts: vec![],
        attrs: vec![],
        blocks: vec![],
        calls: vec![],
        n_el: 0,
        n_text: 0,
        n_block: 0,
        root_block: None,
        guards: BTreeSet::new(),
        said: HashSet::new(),
        out: Output::default(),
    };
    for (at, code, message) in std::mem::take(&mut em.sc.errors) {
        em.err(at, code, message);
    }
    em.run(func);
    em.out
}

impl<'a> Emitter<'a> {
    fn err(&mut self, at: usize, code: &'static str, message: impl Into<String>) -> String {
        let message = message.into();
        if self.said.insert((at, message.clone())) {
            self.out.problems.push(Problem { at, code, message });
        }
        "null".into()
    }

    fn helper(&mut self, name: &str) -> String {
        self.out.helpers.insert(name.to_string());
        format!("__pe.rust.{}", name)
    }

    fn run(&mut self, func: &'a Func) {
        let Some(code) = &func.code else { return };
        let hooks = self.sc.decls.iter().any(|d| d.kind == DeclKind::State);
        let mut handlers = false;
        code.exprs(&mut |e| handlers = handlers || has_handlers(e));
        if !hooks && !handlers {
            return; // static: the server's alone
        }
        if func.ret.contains('<') {
            self.err(func.at, "LYNRS014", format!("a component with state or event handlers returns Node, not {}: return markup that says what is wrong", func.ret));
            return;
        }
        // What the browser needs: the names in the markup, and what decides which markup it is
        let mut roots = BTreeSet::new();
        let mut any_dynamic = false;
        for (e, at, on, in_loop) in &self.sc.rets {
            let dynamic = on.iter().any(|d| self.sc.decls[*d].dynamic);
            any_dynamic |= dynamic;
            roots.extend(on);
            if let Some(e) = e {
                roots.extend(self.sc.reads(e));
            }
            if *in_loop {
                self.out.problems.push(Problem {
                    at: *at,
                    code: "LYNRS014",
                    message: "a return in a loop can't be followed in a component with state or event handlers: find what it looks for first, then choose the markup with `if` after the loop".into(),
                });
            }
        }
        let _ = any_dynamic;
        fn pages(s: &Scope, e: &Expr, on: &BTreeSet<usize>, out: &mut BTreeSet<usize>) {
            if page_call(e).is_some() {
                out.extend(on);
                out.extend(s.reads(e));
            }
            let mut on = on.clone();
            match &e.kind {
                Kind::If(c, ..) | Kind::Match(c, _) | Kind::While(c, _) | Kind::For(_, c, _) => on.extend(s.reads(c)),
                _ => {}
            }
            e.children(&mut |c| pages(s, c, &on, out));
        }
        code.exprs(&mut |e| pages(&self.sc, e, &BTreeSet::new(), &mut roots));
        for c in &self.sc.calls {
            roots.extend(self.sc.reads(c.target));
            c.options.iter().flat_map(|o| o.1).for_each(|e| roots.extend(self.sc.reads(e)));
        }
        self.sc.need(roots);
        if !self.out.problems.is_empty() {
            return;
        }

        self.out.plan.island = true;
        let derived = self.walk(code, Mode::Derived);
        let has_locals = self.body_decls.iter().any(|d| self.sc.decls[*d].needed && self.sc.decls[*d].kind != DeclKind::State);
        if self.dynamic_returns {
            let id = self.root_block.unwrap();
            let body = self.walk(code, Mode::Render);
            self.blocks.push((id, body));
            self.out.features.blocks = true;
        }
        let mut page = Vec::new();
        for kind in self.page_kinds.clone() {
            let body = self.walk(code, Mode::Page(kind));
            page.push(format!("    {{ kind: \"{}\", fn: {} }}", kind, body));
        }
        if !self.out.problems.is_empty() {
            return;
        }
        self.finish(func, derived, has_locals, page);
    }

    fn walk(&mut self, code: &'a Block, mode: Mode) -> String {
        self.mode = mode;
        self.pc = TRUE;
        self.certain = true;
        self.barrier = false;
        self.point = code.span.start;
        self.env.clear();
        self.owners = vec![None];
        self.temps.clear();
        self.used.clear();
        self.in_body = true;
        self.inline = false;
        let body = self.stmts(code, true);
        self.in_body = false;
        let temps = std::mem::take(&mut self.temps);
        let page = if matches!(mode, Mode::Page(_)) { "let __t = null; " } else { "" };
        format!("(__s, __p) => {{ {}{}{} }}", declare(&temps), page, body)
    }

    // --- what is sent -------------------------------------------------------------------------------------------------

    fn finish(&mut self, func: &'a Func, derived: String, has_locals: bool, page: Vec<String>) {
        let n = self.sc.decls.len();
        let demand = self.facts.demand(n);
        let (sent, vague) = self.facts.sent(&demand);
        for (at, pos) in vague {
            let line = line_of(self.src, pos);
            self.err(at, "LYNRS014", format!("the server can't tell whether this holds for the visitor, so neither whether the page may have what line {} reads: write what the server decides as a condition of its own (`if is_admin && ...`)", line));
        }
        if self.facts.bdd.too_big() {
            self.err(func.at, "LYNRS014", "this component has too many conditions to follow: split it");
        }
        if !self.out.problems.is_empty() {
            return;
        }
        let ite = |v: usize, yes: String, no: String| match (yes.as_str(), no.as_str()) {
            ("true", "false") => format!("__isl.is({})", v),
            _ => format!("__isl.ite({}, || {}, || {})", v, yes, no),
        };
        // What the server computes, where
        for op in std::mem::take(&mut self.ops) {
            let when = self.facts.bdd.project(op.when);
            let what = if op.cond { format!("__isl.{}({}, || ({}));", if op.risky { "try_cond" } else { "cond" }, op.k, op.text) } else {
                let f = if self.values[op.k].risky { "try_value" } else { "value" };
                let need = &self.values[op.k].need;
                let (a, b) = if need.all { (String::new(), String::new()) } else { ("lyn::rt::pick(".into(), format!(", {:?})", need.write())) };
                format!("__isl.{}({}, || {});", f, op.k, op.text.replace('\u{2}', &a).replace('\u{3}', &b))
            };
            let text = if when == TRUE { what } else { format!("if {} {{ {} }}", self.facts.bdd.write(when, &ite), what) };
            self.out.plan.inserts.entry(op.point).or_default().push((text, Some(op.at)));
        }
        // What goes with the page
        let mut send = String::new();
        let mut live = String::new();
        let mut order: Vec<(What, F)> = sent.into_iter().collect();
        order.sort_by_key(|(w, _)| match w {
            What::State(d) => (0, *d),
            What::Value(v) => (1, *v),
            What::Local(l) => (2, *l),
        });
        for (what, when) in order {
            if when == FALSE {
                continue;
            }
            let test = self.facts.bdd.write(when, &ite);
            match what {
                What::State(d) => {
                    let (name, after, live_of) = {
                        let x = &self.sc.decls[d];
                        (x.name.clone(), x.after, x.live.clone())
                    };
                    self.out.plan.inserts.entry(after).or_default().push((format!(" __isl.state({}, || lyn::rt::to_json(&{}));", js_str(&name), name), None));
                    send.push_str(&format!("if {} {{ __isl.send_state({}); }} ", test, js_str(&name)));
                    if let Some(Live { channel, named, f, args }) = live_of {
                        if self.known.admin.contains(&f) {
                            let at = self.sc.decls[d].pos;
                            self.for_console(&f, at);
                        }
                        self.out.rpcs.insert(f.clone());
                        self.out.channels.insert((channel.clone(), f.clone()));
                        let channel = named.map_or(js_str(&channel), |a| format!("&{}", one_line(&self.src[a.span.start..a.span.end])));
                        self.out.features.live = true;
                        self.out.features.server = true;
                        // (the request is not for the browser: the server has the next one itself)
                        let req = self.known.requests.get(&f).cloned().unwrap_or_default();
                        let list: Vec<String> = args.iter().enumerate().filter(|(i, _)| !req.contains(i)).map(|(_, a)| format!("lyn::rt::to_json(&({}))", one_line(&self.src[a.span.start..a.span.end]))).collect();
                        self.out.plan.inserts.entry(after).or_default().push((format!(" __isl.live({}, {}, {}, vec![{}]);", js_str(&name), channel, js_str(&f), list.join(", ")), None));
                        live.push_str(&format!("if {} {{ __isl.send_live({}); }} ", test, js_str(&name)));
                    }
                }
                What::Value(v) => send.push_str(&format!("if {} {{ __isl.send_value({}); }} ", test, v)),
                What::Local(_) => {}
            }
        }
        send.push_str(&live);
        self.out.plan.send = send;

        // The guards of values only some visitors need
        let fill = |em: &mut Self, js: &str| -> String {
            let mut js = js.to_string();
            for ids in em.guards.clone() {
                let mark = guard_mark(&ids);
                let mut f = FALSE;
                for d in &ids {
                    f = em.facts.bdd.or(f, demand[*d]);
                }
                let f = em.facts.bdd.project(f);
                let text = if f == TRUE { String::new() } else {
                    format!("{} && ", em.answer_js(f))
                };
                js = js.replace(&mark, &text);
            }
            js
        };
        let derived = fill(self, &derived);
        let blocks: Vec<(usize, String)> = std::mem::take(&mut self.blocks);
        let blocks: Vec<String> = blocks.iter().map(|(id, b)| format!("    {}: {}", id, fill(self, b))).collect();
        let page: Vec<String> = page.iter().map(|b| fill(self, b)).collect();

        let mut parts = Vec::new();
        let mut list = |name: &str, open: &str, close: &str, of: &[String]| {
            if !of.is_empty() {
                parts.push(format!("  {}: {}\n{}\n  {}", name, open, of.join(",\n"), close));
            }
        };
        list("calls", "[", "]", &self.calls);
        list("events", "[", "]", &self.events);
        list("texts", "{", "}", &self.texts);
        list("attrs", "[", "]", &self.attrs);
        list("blocks", "{", "}", &blocks);
        list("page", "[", "]", &page);
        let contexts: Vec<String> = self.sc.decls.iter().filter_map(|d| d.context.as_ref().map(|c| format!("{}: {}", js_str(&d.name), js_str(c)))).collect();
        if !contexts.is_empty() {
            self.out.features.context = true;
            parts.push(format!("  context: {{ {} }}", contexts.join(", ")));
        }
        if self.sc.decls.iter().any(|d| d.live.is_some()) {
            parts.push("  live: true".into());
        }
        if parts.is_empty() {
            self.out.plan = Plan { dropped: std::mem::take(&mut self.out.plan.dropped), ..Plan::default() };
            return;
        }
        let register = format!("window.__lyn.register({}, {{\n{}\n}});\n", js_str(&func.name), parts.join(",\n"));
        let derived = if has_locals { format!("  const __derived = {};\n", derived) } else { String::new() };
        // (an exception in one component's code leaves the others working)
        self.out.js = format!("window.__lyn && window.__lyn.guard({}, () => {{\n{}{}}});\n", js_str(&func.name), derived, register);
    }

    // --- statements ---------------------------------------------------------------------------------------------------

    fn writes_in(&self, span: Span) -> Vec<usize> {
        (0..self.sc.decls.len())
            .filter(|d| {
                let d = &self.sc.decls[*d];
                (self.inline || d.needed && d.dynamic) && d.kind != DeclKind::State && d.writes.iter().any(|w| *w >= span.start && *w < span.end)
            })
            .collect()
    }

    /// Whether the browser runs this code of the body: it gives a value to a local that is needed, or returns.
    fn relevant(&self, e: &Expr) -> bool {
        if self.inline {
            return true;
        }
        if !self.writes_in(e.span).is_empty() || has_return(e) || jumps(e) {
            return true;
        }
        match self.mode {
            Mode::Page(k) => e.any(&mut |x| page_call(x).is_some_and(|p| p.0 == k)),
            _ => e.any(&mut |x| page_call(x).is_some()),
        }
    }

    fn set_owners(&mut self, e: &Expr) -> Vec<Option<usize>> {
        let was = self.owners.clone();
        if self.inline {
            return was;
        }
        let mut now: Vec<Option<usize>> = self.writes_in(e.span).into_iter().map(Some).collect();
        let pages = e.any(&mut |x| page_call(x).is_some()) && matches!(self.mode, Mode::Page(_));
        if has_return(e) || pages || now.is_empty() || self.ends_body(e) {
            now = vec![None];
        }
        self.owners = now;
        was
    }

    /// Whether `e` is (around) what the component returns at its end.
    fn ends_body(&self, e: &Expr) -> bool {
        self.sc.rets.iter().any(|r| r.1 >= e.span.start && r.1 < e.span.end)
    }

    fn stmts(&mut self, b: &'a Block, body: bool) -> String {
        let mut out = String::new();
        let n = b.stmts.len();
        for (i, s) in b.stmts.iter().enumerate() {
            if self.certain && !self.inline {
                self.point = s.span.start;
            }
            let point = self.point;
            match &s.kind {
                StmtKind::Let(p, _, value, other) => out.push_str(&self.let_js(p, value, other, s)),
                StmtKind::Expr(e, semi) => {
                    if body && i + 1 == n && !semi {
                        out.push_str(&self.tail(e));
                    } else if self.inline || self.relevant(e) || !matches!(self.mode, Mode::Page(_)) {
                        out.push_str(&self.stmt_expr(e));
                    }
                }
                StmtKind::Item(_) => {
                    if self.inline {
                        self.err(s.span.start, "LYNRS012", "the browser can't run an item declared here: move it to the top of the file");
                    }
                }
            }
            if self.certain && !self.inline {
                self.point = point;
                if self.barrier {
                    self.certain = false;
                }
            }
        }
        out
    }

    /// The end of the body, through `if`, `match` and blocks: each end is a return.
    fn tail(&mut self, e: &'a Expr) -> String {
        match &e.kind {
            Kind::Paren(x) if !matches!(x.kind, Kind::Jsx(_)) => self.tail(x),
            Kind::Block(b) => self.stmts(b, true),
            Kind::Return(v) => self.ret(v.as_deref(), e.span.start),
            Kind::If(_, _, Some(_)) => self.if_stmt(e, End::Return),
            Kind::Match(..) => self.match_stmt(e, End::Return),
            _ => self.ret(Some(e), e.span.start),
        }
    }

    fn version(&mut self, d: usize, s: Sym) {
        let v = self.facts.fresh();
        self.env.insert(d, (v, Rc::new(s)));
    }

    fn sym_of(&self, d: usize) -> Rc<Sym> {
        self.env.get(&d).map_or_else(|| Rc::new(Sym::State), |(_, s)| s.clone())
    }

    /// What is read next is for this local.
    fn own(&mut self, d: usize) -> Vec<Option<usize>> {
        let now = if self.inline { self.owners.clone() } else { vec![Some(d)] };
        std::mem::replace(&mut self.owners, now)
    }

    /// `(mark)value`, where the mark becomes the condition under which a visitor needs these locals.
    fn guarded(&mut self, ids: Vec<usize>, js: String) -> String {
        if self.inline {
            return js;
        }
        let mark = guard_mark(&ids);
        self.guards.insert(ids);
        if js.contains("=>") {
            return format!("{}({})", mark, js);
        }
        format!("{}{}", mark, js)
    }

    fn let_js(&mut self, p: &'a Pat, value: &'a Option<Expr>, other: &'a Option<Block>, s: &'a Stmt) -> String {
        if value.as_ref().is_some_and(|e| hook_of(e).is_some()) {
            return match self.inline {
                true => self.err(s.span.start, "LYNRS003", "state is declared at the top of the component"),
                false => {
                    let span = s.span;
                    if self.mode == Mode::Derived {
                        if let Some(i) = (0..self.sc.calls.len()).find(|i| self.sc.calls[*i].at >= span.start && self.sc.calls[*i].at < span.end) {
                            self.call_spec(i);
                        }
                    }
                    String::new()
                }
            };
        }
        let mut names = Vec::new();
        p.names(&mut names);
        let ids: Vec<usize> = names.iter().filter_map(|(n, _)| self.decl_of(n, p.span)).collect();
        if !self.inline {
            self.body_decls.extend(&ids);
        }
        let wanted = self.inline || ids.iter().any(|d| self.sc.decls[*d].needed);
        let leaves = other.as_ref().is_some_and(|b| b.stmts.iter().any(|s| matches!(&s.kind, StmtKind::Expr(e, _) if has_return(e))));
        // A handler: its code is the browser's alone
        if let (false, [d]) = (self.inline, ids.as_slice()) {
            if let Some(c) = self.sc.decls[*d].closure {
                if self.only_browser(*d, c) && !self.out.plan.dropped.contains(&s.span) {
                    self.out.plan.dropped.push(s.span);
                }
            }
        }
        if !wanted && !leaves {
            for d in ids {
                // (nothing the browser reads needs it: only what a condition of the server asks may)
                if self.sc.decls[d].dynamic {
                    self.version(d, Sym::Mixed);
                }
            }
            return String::new();
        }
        let Some(e) = value else {
            for d in &ids {
                self.version(*d, Sym::State);
            }
            return format!("let {}; ", ids.iter().map(|d| self.sc.decls[*d].js.clone()).collect::<Vec<_>>().join(", "));
        };
        if let (PatKind::Bind(_, _, None), [d], None) = (&p.kind, ids.as_slice(), other) {
            let d = *d;
            let was = self.own(d);
            let (js, sym) = if let Some(c) = self.sc.decls[d].closure {
                (self.closure_let(d, c), Sym::State)
            } else {
                self.apart = self.sc.decls[d].writes.len() == 1;
                let (js, sym) = self.value(e);
                if let Some(o) = self.from.take() {
                    self.origins.insert(d, o);
                }
                (js, (*sym).clone())
            };
            self.owners = was;
            self.version(d, sym);
            let js = self.guarded(vec![d], js);
            return format!("let {} = {}; ", self.sc.decls[d].js, js);
        }
        // A pattern
        let was = self.owners.clone();
        if !self.inline {
            self.owners = if leaves { vec![None] } else { ids.iter().map(|d| Some(*d)).collect() };
        }
        let dynamic = self.sc.dynamic(e);
        let (test, f) = self.let_cond(p, e, s.span.start);
        self.owners = was;
        let Some(b) = other else {
            let test = if leaves { test } else { self.guarded(ids, test) };
            return format!("{}; ", test);
        };
        let pc = self.pc;
        let certain = self.certain;
        let nf = self.facts.bdd.not(f);
        self.pc = self.facts.bdd.and(pc, nf);
        self.certain &= !dynamic;
        let no = self.stmts(b, false);
        self.certain = certain;
        self.pc = self.facts.bdd.and(pc, f);
        format!("if (!({})) {{ {}}} ", test, no)
    }

    /// Whether a closure is only used by handlers (or changes state), so the server has no use for it.
    fn only_browser(&self, d: usize, c: &Expr) -> bool {
        if c.any(&mut |x| match &x.kind {
            Kind::Assign(_, t, _) => root_name(t).and_then(|(n, p)| self.sc.resolve(n, p)).is_some_and(|d| self.sc.decls[d].kind == DeclKind::State),
            Kind::Call(f, _) => f.name().is_some_and(|n| BROWSER.contains(&n)),
            _ => false,
        }) {
            return true;
        }
        // Read by code the server runs?
        let mut server = false;
        for x in &self.sc.decls {
            if x.deps.contains(&d) && x.closure.is_none() && x.kind != DeclKind::Bound {
                server = true;
            }
        }
        fn outside(s: &Scope, e: &Expr, d: usize) -> bool {
            fn el(s: &Scope, x: &Element, d: usize) -> bool {
                x.attrs.iter().any(|a| !a.is_event() && matches!(&a.value, AttrValue::Expr(e) if outside(s, e, d)))
                    || x.children.iter().any(|c| match c {
                        Child::Expr(e) => outside(s, e, d),
                        Child::Element(x) => el(s, x, d),
                        _ => false,
                    })
            }
            match &e.kind {
                Kind::Jsx(x) => el(s, x, d),
                Kind::Path(p) if p.len() == 1 => s.resolve(&p[0], e.span.start) == Some(d),
                _ => {
                    let mut f = false;
                    e.children(&mut |c| f = f || outside(s, c, d));
                    f
                }
            }
        }
        !server && !self.sc.rets.iter().any(|r| r.0.is_some_and(|e| outside(&self.sc, e, d)))
    }

    fn closure_let(&mut self, d: usize, c: &'a Expr) -> String {
        let Kind::Closure(ps, body) = &c.kind else { return "null".into() };
        let acts = c.any(&mut |x| match &x.kind {
            Kind::Assign(_, t, _) => root_name(t).and_then(|(n, p)| self.sc.resolve(n, p)).is_some_and(|d| self.sc.decls[d].kind == DeclKind::State),
            Kind::Call(f, _) => match f.name() {
                Some(n) => match self.sc.resolve(n, f.span.start) {
                    Some(x) => self.acting_closures.contains(&x),
                    None => self.known.fns.contains_key(n) || BROWSER.contains(&n),
                },
                None => false,
            },
            _ => false,
        });
        if acts {
            self.acting_closures.insert(d);
        }
        let (js, is_async) = self.run_later(|em| em.arrow(ps, body, ""));
        if is_async {
            self.async_closures.insert(d);
        }
        js
    }

    /// Writes code that runs when something happens: the state may be another by then.
    fn run_later<T>(&mut self, f: impl FnOnce(&mut Self) -> T) -> T {
        let pc = self.pc;
        self.pc = self.facts.bdd.project(pc);
        let env = self.env.clone();
        let was = (std::mem::replace(&mut self.handler, true), std::mem::replace(&mut self.inline, true));
        let r = f(self);
        (self.handler, self.inline) = was;
        self.env = env;
        self.pc = pc;
        r
    }

    /// `(a, b) => { ... }`, and whether it is async.
    fn arrow(&mut self, ps: &'a [Pat], body: &'a Expr, before: &str) -> (String, bool) {
        let temps = std::mem::take(&mut self.temps);
        let awaits = std::mem::take(&mut self.awaits);
        let mut params: Vec<String> = Vec::new();
        for p in ps {
            params.push(self.param(p));
        }
        let code = self.body_of(body);
        let temps = std::mem::replace(&mut self.temps, temps);
        let is_async = std::mem::replace(&mut self.awaits, awaits);
        let mut list = before.to_string();
        if !list.is_empty() && !params.is_empty() {
            list.push_str(", ");
        }
        list.push_str(&params.join(", "));
        let head = if is_async { "async " } else { "" };
        let js = match code.strip_prefix("return ").and_then(|c| c.strip_suffix("; ")) {
            Some(v) if temps.is_empty() => format!("{}({}) => ({})", head, list, v),
            _ => format!("{}({}) => {{ {}{}}}", head, list, declare(&temps), code),
        };
        (js, is_async)
    }

    fn param(&mut self, p: &'a Pat) -> String {
        match &p.kind {
            PatKind::Bind(n, _, None) => self.decl_of(n, p.span).map_or(n.clone(), |d| self.sc.decls[d].js.clone()),
            PatKind::Ref(p) => self.param(p),
            PatKind::Tuple(ps) => {
                let parts: Vec<String> = ps.iter().map(|p| self.param(p)).collect();
                format!("[{}]", parts.join(", "))
            }
            PatKind::Wild => format!("__x{}", self.facts.fresh()),
            PatKind::Struct(_, fs) => {
                let parts: Vec<String> = fs.iter().map(|(n, p)| format!("{}: {}", n, self.param(p))).collect();
                format!("{{{}}}", parts.join(", "))
            }
            _ => self.err(p.span.start, "LYNRS012", "this pattern can't be translated for the browser: take the whole value and look into it"),
        }
    }

    /// The statements of an expression's value: `...; return v; `
    fn body_of(&mut self, e: &'a Expr) -> String {
        match &e.kind {
            Kind::Block(b) if b.only().is_none() => {
                let was = std::mem::replace(&mut self.inline, true);
                let mut out = String::new();
                let n = b.stmts.len();
                let pc = self.pc;
                for (i, s) in b.stmts.iter().enumerate() {
                    out.push_str(&match &s.kind {
                        StmtKind::Expr(e, false) if i + 1 == n => self.body_of(e),
                        StmtKind::Expr(e, _) => self.stmt_expr(e),
                        StmtKind::Let(p, _, v, o) => self.let_js(p, v, o, s),
                        StmtKind::Item(_) => self.err(s.span.start, "LYNRS012", "the browser can't run an item declared here: move it to the top of the file"),
                    });
                }
                self.pc = pc;
                self.inline = was;
                out
            }
            Kind::Block(b) => self.body_of(b.only().unwrap()),
            Kind::If(_, _, other) if other.is_none() || self.sc.ty(e) == Ty::Unknown && !e.has_markup() => {
                let was = std::mem::replace(&mut self.inline, true);
                let js = self.if_stmt(e, End::Value);
                self.inline = was;
                js
            }
            Kind::Assign(..) | Kind::For(..) | Kind::While(..) | Kind::Loop(_) | Kind::Return(_) | Kind::Break(_) | Kind::Continue => {
                let was = std::mem::replace(&mut self.inline, true);
                let js = self.stmt_expr(e);
                self.inline = was;
                js
            }
            Kind::Match(..) if self.sc.ty(e) == Ty::Unknown && !e.has_markup() => {
                let was = std::mem::replace(&mut self.inline, true);
                let js = self.match_stmt(e, End::Value);
                self.inline = was;
                js
            }
            Kind::Method(recv, name, _, args) if self.change(recv, name, args, e, true).is_some() => {
                self.change(recv, name, args, e, false).unwrap()
            }
            _ => {
                let v = self.js(e);
                format!("return {}; ", v)
            }
        }
    }

    fn branch(&mut self, e: &'a Expr, end: End) -> String {
        match end {
            End::Value => return self.body_of(e),
            End::Return => return self.tail(e),
            End::Nothing => {}
        }
        match &e.kind {
            Kind::Block(b) => self.stmts(b, false),
            _ => self.stmt_expr(e),
        }
    }

    /// `if` as a statement; with `value`, what its branches give is returned.
    fn if_stmt(&mut self, e: &'a Expr, end: End) -> String {
        let Kind::If(c, then, other) = &e.kind else { unreachable!() };
        let dynamic = self.sc.dynamic(c);
        let owners = self.set_owners(e);
        let wraps = self.wraps.len();
        let (js, f) = self.cond(c);
        let ids: Vec<usize> = self.owners.iter().flatten().copied().collect();
        let js = if self.owners.contains(&None) { js } else { self.guarded(ids, js) };
        self.owners = owners;
        let (pc, certain, env) = (self.pc, self.certain, self.env.clone());
        self.certain &= !dynamic;
        self.pc = self.facts.bdd.and(pc, f);
        let yes = match end {
            End::Value => self.block_value(then),
            _ => self.stmts(then, end == End::Return),
        };
        let (pc1, env1) = (self.pc, std::mem::replace(&mut self.env, env));
        self.wraps.truncate(wraps);
        let nf = self.facts.bdd.not(f);
        self.pc = self.facts.bdd.and(pc, nf);
        let no = other.as_ref().map(|o| self.branch(o, end));
        let (pc1, pc2) = (if diverges(then) { FALSE } else { pc1 }, if other.as_ref().is_some_and(|o| matches!(&o.kind, Kind::Block(b) if diverges(b))) { FALSE } else { self.pc });
        self.join_env(f, env1, pc1 == FALSE, pc2 == FALSE);
        self.pc = self.facts.bdd.or(pc1, pc2);
        self.certain = certain;
        match no {
            Some(no) => format!("if ({}) {{ {}}} else {{ {}}} ", js, yes, no),
            None => format!("if ({}) {{ {}}} ", js, yes),
        }
    }

    fn block_value(&mut self, b: &'a Block) -> String {
        let mut out = String::new();
        let n = b.stmts.len();
        for (i, s) in b.stmts.iter().enumerate() {
            out.push_str(&match &s.kind {
                StmtKind::Expr(e, false) if i + 1 == n => self.body_of(e),
                StmtKind::Expr(e, _) => self.stmt_expr(e),
                StmtKind::Let(p, _, v, o) => self.let_js(p, v, o, s),
                StmtKind::Item(_) => String::new(),
            });
        }
        out
    }

    /// After an `if`: each local has the value of the branch that ran. `env1` is what the first left; `self.env` the
    /// other. A branch that returned leaves nothing.
    fn join_env(&mut self, f: F, env1: HashMap<usize, (usize, Rc<Sym>)>, gone1: bool, gone2: bool) {
        if gone2 {
            self.env = env1;
            return;
        }
        if gone1 {
            return;
        }
        for (d, (v1, s1)) in env1 {
            match self.env.get(&d).cloned() {
                Some((v2, _)) if v1 == v2 => {}
                Some((_, s2)) => {
                    let s = self.facts.join(f, &s1, &s2);
                    let v = self.facts.fresh();
                    self.env.insert(d, (v, s));
                }
                None => {
                    self.env.insert(d, (v1, s1));
                }
            }
        }
    }

    fn match_stmt(&mut self, e: &'a Expr, end: End) -> String {
        let Kind::Match(subject, arms) = &e.kind else { unreachable!() };
        let dynamic = self.sc.dynamic(subject) || arms.iter().any(|a| a.guard.as_ref().is_some_and(|g| self.sc.dynamic(g)));
        let owners = self.set_owners(e);
        let root = self.owners.contains(&None);
        let ids: Vec<usize> = self.owners.iter().flatten().copied().collect();
        let tmp = self.temp();
        let mut tests = Vec::new();
        let (pc, certain, env) = (self.pc, self.certain, self.env.clone());
        let mut rest = pc;
        let mut ends: Vec<(F, F, HashMap<usize, (usize, Rc<Sym>)>, bool)> = Vec::new();
        let subject_js = if dynamic || self.rust_of(subject).is_none() {
            self.apart = true;
            let s = self.matched(subject);
            self.apart = false;
            let from = self.from.take();
            for a in arms {
                self.bind_origin(&a.pat, from.clone());
            }
            Some(s)
        } else {
            None
        };
        for (i, a) in arms.iter().enumerate() {
            self.pc = rest;
            self.env = env.clone();
            let wraps = self.wraps.len();
            let mine = self.owners.clone();
            let last = i + 1 == arms.len() && a.guard.is_none();
            let (js, f) = self.arm_test(a, subject, subject_js.is_some().then_some(&tmp), last);
            self.owners = owners.clone();
            self.pc = self.facts.bdd.and(rest, f);
            self.certain = certain && !dynamic;
            let code = self.branch(&a.body, end);
            self.certain = certain;
            self.wraps.truncate(wraps);
            let gone = matches!(&a.body.kind, Kind::Block(b) if diverges(b)) || matches!(a.body.kind, Kind::Return(_) | Kind::Break(_) | Kind::Continue);
            ends.push((f, if gone { FALSE } else { self.pc }, std::mem::take(&mut self.env), gone));
            let nf = self.facts.bdd.not(f);
            rest = self.facts.bdd.and(rest, nf);
            tests.push((js, code));
            self.owners = mine;
        }
        self.owners = owners;
        // The last arm's values, then those before it
        let mut after = FALSE;
        for (_, end, _, _) in &ends {
            after = self.facts.bdd.or(after, *end);
        }
        self.env = env;
        let mut first = true;
        for (f, _, env1, gone) in ends.into_iter().rev() {
            if gone {
                continue;
            }
            if first {
                self.env = env1;
                first = false;
            } else {
                self.join_env(f, env1, false, false);
            }
        }
        self.pc = after;
        let mut out = String::new();
        if let Some(s) = subject_js {
            let s = if root { s } else { self.guarded(ids, s) };
            out.push_str(&format!("{} = {}; ", tmp, s));
        }
        for (i, (js, code)) in tests.iter().enumerate() {
            out.push_str(if i > 0 { "else " } else { "" });
            out.push_str(&if js == "true" { format!("{{ {}}} ", code) } else { format!("if ({}) {{ {}}} ", js, code) });
        }
        out
    }

    /// What a `match` looks at: a server function's `Result` with both its sides.
    fn matched(&mut self, e: &'a Expr) -> String {
        if let Kind::Call(f, args) = &e.bare().kind {
            if let Some(n) = f.name().filter(|n| self.handler && self.known.results.contains(*n) && self.sc.resolve(n, f.span.start).is_none()) {
                let call = self.rpc(n, args, e.span.start);
                let h = self.helper("rs_result");
                return format!("(await {}({}))", h, call.trim_start_matches("(await ").strip_suffix(')').unwrap_or(&call));
            }
        }
        self.js(e)
    }

    /// The type of what `matched` gives.
    fn matched_ty(&self, e: &'a Expr) -> Ty {
        let t = self.sc.ty(e);
        match &e.bare().kind {
            Kind::Call(f, _) if self.handler && f.name().is_some_and(|n| self.known.results.contains(n) && self.sc.resolve(n, f.span.start).is_none()) => Ty::Result(Box::new(t)),
            _ => t,
        }
    }

    fn arm_test(&mut self, a: &'a Arm, subject: &'a Expr, tmp: Option<&String>, last: bool) -> (String, F) {
        let (mut js, mut f);
        match tmp {
            None => {
                // The server's
                if matches!(a.pat.kind, PatKind::Wild) || (last && !binds(&a.pat)) {
                    (js, f) = ("true".into(), TRUE);
                } else {
                    (js, f) = self.server_let(&a.pat, subject, a.pat.span.start);
                }
                if let Some(g) = &a.guard {
                    let pc = self.pc;
                    self.pc = self.facts.bdd.and(pc, f);
                    let (gj, gf) = self.cond(g);
                    self.pc = pc;
                    f = self.facts.bdd.and(f, gf);
                    js = format!("{} && {}", js, gj);
                }
            }
            Some(t) => {
                let ty = self.matched_ty(subject);
                let t = t.clone();
                let (test, binds) = self.pat_js(&a.pat, &t, &ty);
                f = if last || matches!(a.pat.kind, PatKind::Wild | PatKind::Bind(_, _, None)) { TRUE } else { self.pattern_atom(&a.pat, subject) };
                js = if last { "true".into() } else { test };
                let sym = self.known_of(subject);
                self.bound(&a.pat, sym);
                if !binds.is_empty() {
                    js = format!("{} && ({}, true)", js, binds.join(", "));
                }
                if let Some(g) = &a.guard {
                    let pc = self.pc;
                    self.pc = self.facts.bdd.and(pc, f);
                    let (gj, gf) = self.cond(g);
                    self.pc = pc;
                    f = self.facts.bdd.and(f, gf);
                    js = format!("{} && {}", js, gj);
                }
            }
        }
        let js = js.strip_prefix("true && ").map(str::to_string).unwrap_or(js);
        (js, f)
    }

    /// The names of a pattern over something that depends on state.
    fn bound(&mut self, p: &'a Pat, sym: Sym) {
        let mut names = Vec::new();
        p.names(&mut names);
        for (n, _) in names {
            if let Some(d) = self.decl_of(&n, p.span) {
                self.version(d, sym.clone());
            }
        }
    }

    /// What is known of the names a pattern takes out of `e`.
    fn known_of(&mut self, e: &'a Expr) -> Sym {
        let s = self.sym(e);
        self.inside(&s)
    }

    fn inside(&mut self, s: &Sym) -> Sym {
        match s {
            Sym::Some(x) => (**x).clone(),
            Sym::None | Sym::State => Sym::State,
            Sym::Item => Sym::Item,
            Sym::Ite(c, a, b) => {
                let (a, b) = (self.inside(a), self.inside(b));
                (*self.facts.join(*c, &Rc::new(a), &Rc::new(b))).clone()
            }
            _ => Sym::Mixed,
        }
    }

    /// What is known of a value.
    fn sym(&mut self, e: &'a Expr) -> Rc<Sym> {
        match &e.kind {
            Kind::Paren(x) | Kind::Ref(_, x) | Kind::Unary("*", x) => return self.sym(x),
            Kind::Block(b) if b.only().is_some() => return self.sym(b.only().unwrap()),
            Kind::Path(p) if p.len() == 1 && p[0] == "None" => return Rc::new(Sym::None),
            Kind::Call(f, args) if args.len() == 1 && matches!(&f.kind, Kind::Path(p) if p.last().is_some_and(|n| n == "Some")) => {
                let x = self.sym(&args[0]);
                return Rc::new(Sym::Some(x));
            }
            Kind::Method(x, m, _, a) if a.is_empty() && matches!(m.as_str(), "clone" | "as_ref" | "as_deref" | "to_owned") && self.sc.dynamic(x) => return self.sym(x),
            _ => {}
        }
        if let Some((name, at)) = e.name().map(|n| (n, e.bare().span.start)) {
            if let Some(d) = self.sc.resolve(name, at) {
                if let Some((_, s)) = self.env.get(&d) {
                    return s.clone();
                }
            }
        }
        if !self.sc.dynamic(e) {
            return Rc::new(match self.rust_of(e) {
                Some((text, key, until)) => Sym::Server(text, key, until),
                None if self.reads_items(e) => Sym::Item,
                None => Sym::Mixed,
            });
        }
        if matches!(e.kind, Kind::If(..) | Kind::Match(..) | Kind::Block(_) | Kind::Closure(..) | Kind::Jsx(_)) {
            let reads: Vec<usize> = self.sc.reads(e).into_iter().collect();
            let mixed = reads.iter().any(|d| !self.sc.decls[*d].dynamic || self.env.get(d).is_some_and(|s| self.facts.mixed(&s.1)));
            return Rc::new(if mixed { Sym::Mixed } else { Sym::State });
        }
        self.split(e, &mut |_, leaf| Rc::new(leaf), &mut |em, c, a, b| em.facts.join(c, &a, &b))
    }

    fn reads_items(&self, e: &Expr) -> bool {
        self.sc.reads(e).iter().any(|d| {
            let x = &self.sc.decls[*d];
            x.kind == DeclKind::Bound && x.ty != Ty::Event && (self.sc.resolve(&x.name, self.point) != Some(*d)) || matches!(self.env.get(d).map(|s| &*s.1), Some(Sym::Item))
        })
    }

    /// `e` for each of the values its locals may have: what is known of it then, joined under the conditions for it.
    fn split<R>(&mut self, e: &'a Expr, leaf: &mut dyn FnMut(&mut Self, Sym) -> R, join: &mut dyn FnMut(&mut Self, F, R, R) -> R) -> R {
        let mut state = false;
        let mut item = false;
        let mut locals: Vec<(usize, Rc<Sym>)> = Vec::new();
        for d in self.sc.reads(e) {
            let x = &self.sc.decls[d];
            if x.after >= e.span.start && x.scope_end <= e.span.end {
                continue; // its own
            }
            match x.kind {
                DeclKind::State => state = true,
                DeclKind::Bound if x.ty == Ty::Event => state = true,
                _ => match self.env.get(&d) {
                    Some((_, s)) => locals.push((d, s.clone())),
                    None if x.dynamic => state = true,
                    None => {}
                },
            }
        }
        item |= self.reads_items(e);
        self.split_on(e, locals, 0, state, item, &mut 64, leaf, join)
    }

    #[allow(clippy::too_many_arguments)]
    fn split_on<R>(&mut self, e: &'a Expr, locals: Vec<(usize, Rc<Sym>)>, from: usize, state: bool, item: bool, left: &mut usize, leaf: &mut dyn FnMut(&mut Self, Sym) -> R, join: &mut dyn FnMut(&mut Self, F, R, R) -> R) -> R {
        for i in from..locals.len() {
            let s = locals[i].1.clone();
            let (c, a, b) = match &*s {
                Sym::Ite(c, a, b) => (*c, a.clone(), b.clone()),
                Sym::Bool(f) if *f > TRUE => (*f, Rc::new(Sym::Bool(TRUE)), Rc::new(Sym::Bool(FALSE))),
                Sym::Some(x) if matches!(&**x, Sym::Ite(..)) => {
                    let Sym::Ite(c, a, b) = &**x else { unreachable!() };
                    (*c, Rc::new(Sym::Some(a.clone())), Rc::new(Sym::Some(b.clone())))
                }
                _ => continue,
            };
            if *left == 0 {
                return leaf(self, Sym::Mixed);
            }
            *left -= 1;
            let pc = self.pc;
            let (mut yes, mut no) = (locals.clone(), locals);
            yes[i].1 = a;
            no[i].1 = b;
            self.pc = self.facts.bdd.and(pc, c);
            let a = self.split_on(e, yes, i, state, item, left, leaf, join);
            let nc = self.facts.bdd.not(c);
            self.pc = self.facts.bdd.and(pc, nc);
            let b = self.split_on(e, no, i, state, item, left, leaf, join);
            self.pc = pc;
            return join(self, c, a, b);
        }
        let mut mixed = false;
        let (mut state, mut item) = (state, item);
        let mut values: Vec<(usize, String, String)> = Vec::new();
        let mut until = usize::MAX;
        for (d, s) in &locals {
            match self.text_of(s, &self.sc.decls[*d].ty.clone()) {
                Ok((t, k, u)) => {
                    until = until.min(u);
                    values.push((*d, t, k));
                }
                Err(Sym::State) => state = true,
                Err(Sym::Item) => item = true,
                Err(_) => mixed = true,
            }
        }
        let known = if mixed {
            Sym::Mixed
        } else if state {
            Sym::State
        } else if item {
            Sym::Item
        } else if until <= self.point {
            Sym::Mixed
        } else {
            self.with_values(e, &values, until)
        };
        leaf(self, known)
    }

    /// The Rust of a value that is known, or what it is instead.
    fn text_of(&self, s: &Sym, t: &Ty) -> Result<(String, String, usize), Sym> {
        fn rust(t: &Ty) -> Option<String> {
            Some(match t {
                Ty::Int(false, 64) => "i64".into(),
                Ty::Int(u, b) => format!("{}{}", if *u { "u" } else { "i" }, b).replace("u64", "usize"),
                Ty::Float => "f64".into(),
                Ty::Bool => "bool".into(),
                Ty::Char => "char".into(),
                Ty::Str => "String".into(),
                _ => return None,
            })
        }
        match s {
            Sym::Server(t, k, u) => Ok((t.clone(), k.clone(), *u)),
            Sym::Bool(f) if *f <= TRUE => Ok(((*f == TRUE).to_string(), (*f == TRUE).to_string(), usize::MAX)),
            Sym::None => match t {
                Ty::Opt(x) => rust(x).map(|r| (format!("None::<{}>", r), "None".into(), usize::MAX)).ok_or(Sym::Mixed),
                _ => Err(Sym::Mixed),
            },
            Sym::Some(x) => {
                let inner = match t {
                    Ty::Opt(t) => (**t).clone(),
                    _ => Ty::Unknown,
                };
                self.text_of(x, &inner).map(|(t, k, u)| (format!("Some({})", t), format!("Some({})", k), u))
            }
            Sym::State => Err(Sym::State),
            Sym::Item => Err(Sym::Item),
            _ => Err(Sym::Mixed),
        }
    }

    /// `e` with its locals' values given, for the server to compute.
    fn with_values(&self, e: &Expr, values: &[(usize, String, String)], until: usize) -> Sym {
        let skip: BTreeSet<usize> = values.iter().map(|v| v.0).collect();
        let Some((text, wraps, key, u)) = self.rust_parts_but(e, &skip) else { return Sym::Mixed };
        let text = self.wrapped(text, &wraps);
        if values.is_empty() {
            return Sym::Server(text, key, until.min(u));
        }
        let names: Vec<&str> = values.iter().map(|v| self.sc.decls[v.0].name.as_str()).collect();
        let given: Vec<String> = values
            .iter()
            .map(|(d, t, _)| {
                // (a name's value is used again after this)
                let small = matches!(self.sc.decls[*d].ty, Ty::Int(..) | Ty::Float | Ty::Bool | Ty::Char);
                let name = t.bytes().all(|b| is_ident_byte(b) || b == b'.') && !t.starts_with(|c: char| c.is_ascii_digit());
                if name && !small && t != "true" && t != "false" { format!("{}.clone()", t) } else { t.clone() }
            })
            .collect();
        let keys: Vec<String> = values.iter().map(|(d, _, k)| format!("{}={}", d, k)).collect();
        Sym::Server(format!("{{ let ({},) = ({},); {} }}", names.join(", "), given.join(", "), text), format!("{} where {}", key, keys.join(", ")), until.min(u))
    }

    /// A condition the browser works out, for each of the values its locals may have: `ask` is the Rust that asks it.
    fn leaf_cond(&mut self, e: &'a Expr, ask: &dyn Fn(&str) -> String, key: String) -> F {
        let at = e.span.start;
        let mut n = 0;
        self.split(
            e,
            &mut |em, s| {
                n += 1;
                match s {
                    Sym::Server(text, k, _) => {
                        let text = ask(&text);
                        let k = format!("{} ? {}", key, k);
                        em.server_cond(text, k, at).1
                    }
                    Sym::State => em.state_lit(format!("{} case {}", key, n), None),
                    _ => em.state_lit(format!("{} case {}", key, n), Some(at)),
                }
            },
            &mut |em, c, a, b| em.facts.bdd.ite(c, a, b),
        )
    }

    /// When an Option has a value.
    fn some_cond(&mut self, e: &'a Expr) -> F {
        let s = self.sym(e);
        let key = format!("{} is some", self.canon(e));
        let f = self.some_of(&s, &key, e.span.start, &mut 0);
        if self.handler { self.facts.bdd.project(f) } else { f }
    }

    fn some_of(&mut self, s: &Sym, key: &str, at: usize, n: &mut usize) -> F {
        *n += 1;
        match s {
            Sym::None => FALSE,
            Sym::Some(_) => TRUE,
            Sym::Server(text, k, until) if *until > self.point => self.server_cond(format!("({}).is_some()", text), format!("{} is some", k), at).1,
            Sym::Ite(c, a, b) => {
                let pc = self.pc;
                self.pc = self.facts.bdd.and(pc, *c);
                let a = self.some_of(a, key, at, n);
                let nc = self.facts.bdd.not(*c);
                self.pc = self.facts.bdd.and(pc, nc);
                let b = self.some_of(b, key, at, n);
                self.pc = pc;
                self.facts.bdd.ite(*c, a, b)
            }
            Sym::State => self.state_lit(format!("{} case {}", key, n), None),
            _ => self.state_lit(format!("{} case {}", key, n), Some(at)),
        }
    }

    /// When a bool is true.
    fn truth_of(&mut self, s: &Sym, key: &str, at: usize, n: &mut usize) -> F {
        *n += 1;
        match s {
            Sym::Bool(f) => *f,
            Sym::Server(text, k, until) if *until > self.point => self.server_cond(text.clone(), k.clone(), at).1,
            Sym::Ite(c, a, b) => {
                let a = self.truth_of(a, key, at, n);
                let b = self.truth_of(b, key, at, n);
                self.facts.bdd.ite(*c, a, b)
            }
            Sym::State => self.state_lit(format!("{} case {}", key, n), None),
            _ => self.state_lit(format!("{} case {}", key, n), Some(at)),
        }
    }

    fn pattern_atom(&mut self, p: &'a Pat, subject: &'a Expr) -> F {
        let some = match &p.kind {
            PatKind::TupleStruct(path, ps) if path.last().is_some_and(|n| n == "Some") && ps.iter().all(irrefutable) => Some(true),
            PatKind::Path(path) if path.last().is_some_and(|n| n == "None") => Some(false),
            _ => None,
        };
        if let Some(yes) = some {
            let f = self.some_cond(subject);
            return if yes { f } else { self.facts.bdd.not(f) };
        }
        let pat = one_line(&self.src[p.span.start..p.span.end]);
        let key = format!("{} is {}", self.canon(subject), pat);
        let f = self.leaf_cond(subject, &|t| format!("matches!({}, {})", t, pat), key);
        if self.handler { self.facts.bdd.project(f) } else { f }
    }

    fn state_lit(&mut self, mut key: String, vague: Option<usize>) -> F {
        if self.handler {
            key.push_str(&format!(" #{}", self.facts.fresh()));
        }
        let v = self.facts.atom(key, false, vague);
        self.facts.bdd.lit(v)
    }

    fn local_of(&self, e: &Expr) -> Option<usize> {
        let n = match &e.bare().kind {
            Kind::Method(x, m, _, a) if a.is_empty() && matches!(m.as_str(), "as_ref" | "as_deref" | "clone") => x.name(),
            _ => e.name(),
        }?;
        self.sc.resolve(n, e.bare().span.start).filter(|d| self.sc.decls[*d].dynamic && self.sc.decls[*d].kind == DeclKind::Local)
    }

    /// Code read for some locals only: `other` where no visitor needs them.
    fn if_wanted(&mut self, js: String, other: &str) -> String {
        if self.inline || self.owners.contains(&None) {
            return js;
        }
        let ids: Vec<usize> = self.owners.iter().flatten().copied().collect();
        let g = self.guarded(ids, js);
        format!("(({}) || {})", g, other)
    }

    fn loop_stmt(&mut self, e: &'a Expr) -> String {
        let owners = self.set_owners(e);
        let (pc, certain) = (self.pc, self.certain);
        let changed = self.writes_in(e.span).len().min(3);
        let mut js = String::new();
        for round in 0..=changed {
            let again = format!("{} turn {}", e.span.start, self.facts.fresh());
            let v = self.facts.atom(again, false, None);
            let turn = self.facts.bdd.lit(v);
            let before = self.env.clone();
            let cond_owners = self.owners.clone();
            let code = match &e.kind {
                Kind::For(p, it, b) => {
                    self.apart = true;
                    let list = self.iterable(it);
                    self.apart = false;
                    let from = self.from.take();
                    self.bind_origin(p, from);
                    let list = self.if_wanted(list, "[]");
                    self.pc = self.facts.bdd.and(pc, turn);
                    self.certain = false;
                    let name = self.param(p);
                    let s = self.sym(it);
                    self.bound(p, if matches!(*s, Sym::State) { Sym::State } else { Sym::Item });
                    let inner = std::mem::replace(&mut self.owners, owners.clone());
                    let body = self.stmts(b, false);
                    self.owners = inner;
                    format!("for (const {} of {}) {{ {}}} ", name, list, body)
                }
                Kind::While(c, b) => {
                    let (test, f) = self.cond(c);
                    let test = self.if_wanted(test, "false");
                    let f = self.facts.bdd.and(f, turn);
                    self.pc = self.facts.bdd.and(pc, f);
                    self.certain = false;
                    self.owners = owners.clone();
                    let body = self.stmts(b, false);
                    format!("while ({}) {{ {}}} ", test, body)
                }
                Kind::Loop(b) => {
                    self.pc = self.facts.bdd.and(pc, turn);
                    self.certain = false;
                    self.owners = owners.clone();
                    let body = self.stmts(b, false);
                    format!("for (;;) {{ {}}} ", body)
                }
                _ => unreachable!(),
            };
            self.owners = cond_owners;
            let mut after = std::mem::replace(&mut self.env, before);
            for (d, (_, s)) in after.iter_mut() {
                // What a loop adds up from a list is the browser's number
                if self.sc.decls[*d].ty.is_num() {
                    *s = soften(s);
                }
            }
            self.join_env(turn, after, false, false);
            self.pc = pc;
            if round == 0 {
                js = code;
            }
        }
        self.certain = certain;
        self.owners = owners;
        js
    }

    fn stmt_expr(&mut self, e: &'a Expr) -> String {
        match &e.kind {
            Kind::Paren(x) => self.stmt_expr(x),
            Kind::Block(b) => {
                let js = self.stmts(b, false);
                format!("{{ {}}} ", js)
            }
            Kind::If(..) if self.relevant(e) => self.if_stmt(e, End::Nothing),
            Kind::Match(..) if self.relevant(e) => self.match_stmt(e, End::Nothing),
            Kind::For(..) | Kind::While(..) | Kind::Loop(_) if self.relevant(e) => self.loop_stmt(e),
            Kind::Return(v) => {
                if !self.inline {
                    return self.ret(v.as_deref(), e.span.start);
                }
                let js = v.as_ref().map(|v| self.js(v));
                self.pc = FALSE;
                js.map_or("return; ".into(), |v| format!("return {}; ", v))
            }
            Kind::Break(None) => "break; ".into(),
            Kind::Break(Some(_)) => self.err(e.span.start, "LYNRS012", "the browser can't run `break` with a value: use a variable"),
            Kind::Continue => "continue; ".into(),
            Kind::Assign(op, target, v) => self.assign(op, target, v, e),
            Kind::Method(recv, name, _, args) => {
                if let Some(js) = self.change(recv, name, args, e, false) {
                    return js;
                }
                if self.inline {
                    let v = self.js(e);
                    return format!("{}; ", v);
                }
                String::new()
            }
            _ if page_call(e).is_some() && !self.handler => {
                let (kind, args) = page_call(e).unwrap();
                let Some(arg) = args.first() else {
                    return self.err(e.span.start, "LYNRS012", format!("Page::{}() needs a value", kind));
                };
                match self.mode {
                    Mode::Page(k) if k == kind => {
                        let t = self.sc.ty(arg);
                        let v = self.js(arg);
                        let v = if t == Ty::Str { v } else { format!("{}({})", self.helper("rs_text"), v) };
                        if kind == "head" { format!("__t = (__t || \"\") + {}; ", v) } else { format!("__t = {}; ", v) }
                    }
                    Mode::Derived => {
                        if !self.certain || self.sc.dynamic(arg) {
                            self.page_kinds.insert(kind);
                        }
                        String::new()
                    }
                    _ => String::new(),
                }
            }
            _ if self.inline => {
                if let Kind::Macro(n, _) = &e.kind {
                    if matches!(n.as_str(), "println" | "eprintln" | "print" | "eprint" | "dbg") {
                        let Kind::Macro(_, args) = &e.kind else { unreachable!() };
                        let t = self.format(args, e.span.start);
                        return format!("console.log({}); ", t);
                    }
                }
                let v = self.js(e);
                format!("{}; ", v)
            }
            _ => {
                // The server's, unless it changes something the browser needs
                if let Some(d) = self.writes_in(e.span).first() {
                    let n = self.sc.decls[*d].name.clone();
                    return self.unfollowed(&n, e.span.start);
                }
                String::new()
            }
        }
    }

    fn unfollowed(&mut self, name: &str, at: usize) -> String {
        self.err(at, "LYNRS014", format!("`{}` depends on state, and the browser can't follow how it is changed here: give it a whole value with `{} = ...;`", name, name))
    }

    fn assign(&mut self, op: &'static str, target: &'a Expr, v: &'a Expr, e: &'a Expr) -> String {
        if let Kind::Path(p) = &target.kind {
            if p.len() == 1 && p[0] == "_" {
                return if self.inline { format!("{}; ", self.js(v)) } else { String::new() };
            }
        }
        let Some((name, at)) = root_name(target) else {
            return if self.inline { self.err(target.span.start, "LYNRS012", "the browser can't give this a value") } else { String::new() };
        };
        let Some(d) = self.sc.resolve(name, at) else {
            return if self.inline { self.err(at, "LYNRS012", format!("`{}` isn't a state or a local of this component", name)) } else { String::new() };
        };
        let whole = matches!(target.bare().kind, Kind::Path(_));
        match self.sc.decls[d].kind {
            DeclKind::State => {
                if !self.handler {
                    return self.err(e.span.start, "LYNRS012", format!("`{}` is a state: it changes in an event handler, not while the component renders", name));
                }
                let (tt, vt) = (self.sc.ty(target), self.sc.ty(v));
                self.check_types(&tt, &vt, name, v);
                let place = self.place(target, d);
                let value = self.arith(op, &place, target, v);
                if op != "=" {
                    self.read(What::State(d), at);
                }
                if !whole {
                    self.read(What::State(d), at);
                }
                format!("{} = {}; ", place, value)
            }
            _ if !self.inline && !self.sc.decls[d].needed => String::new(),
            DeclKind::Param if !self.inline => String::new(),
            _ if self.handler && self.body_decls.contains(&d) => self.err(
                e.span.start,
                "LYNRS012",
                format!("`{}` is computed again each time the component renders, so a handler can't keep a value in it: make it a state (`let mut {} = state(...);`)", name, name),
            ),
            _ if !whole => {
                if !self.inline {
                    let n = name.to_string();
                    return self.unfollowed(&n, e.span.start);
                }
                let place = self.place(target, d);
                let value = self.arith(op, &place, target, v);
                format!("{} = {}; ", place, value)
            }
            _ => {
                let was = self.own(d);
                let js = self.sc.decls[d].js.clone();
                let value = if op == "=" {
                    let (value, sym) = self.value(v);
                    self.version(d, (*sym).clone());
                    value
                } else if matches!(op, "&=" | "|=") && self.sc.ty(target) == Ty::Bool {
                    // show &= admin
                    let s = self.sym_of(d);
                    let key = format!("{}${}", js, self.env.get(&d).map_or(0, |x| x.0));
                    let w = self.truth_of(&s, &key, e.span.start, &mut 0);
                    let (b, f) = self.cond(v);
                    let f = if op == "&=" { self.facts.bdd.and(w, f) } else { self.facts.bdd.or(w, f) };
                    self.version(d, Sym::Bool(f));
                    format!("({} {} {})", js, if op == "&=" { "&&" } else { "||" }, b)
                } else {
                    let value = self.arith(op, &js, target, v);
                    let sym = self.changed(d, &[v], &|t, given| format!("{{ let mut __t = {}; __t {} {}; __t }}", t, op, given[0]));
                    self.version(d, sym);
                    value
                };
                self.owners = was;
                let value = self.guarded(vec![d], value);
                format!("{} = {}; ", js, value)
            }
        }
    }

    /// The JavaScript of a place in a state or a local, to give it a value.
    fn place(&mut self, e: &'a Expr, d: usize) -> String {
        match &e.kind {
            Kind::Field(x, n) => {
                let x = self.place(x, d);
                if n.starts_with(|c: char| c.is_ascii_digit()) { format!("{}[{}]", x, n) } else { format!("{}.{}", x, n) }
            }
            Kind::Index(x, i) => {
                // The browser would make a map of the list, and its len() would be nothing
                if matches!(self.sc.ty(x), Ty::List(_)) && self.sc.ty(i) == Ty::Str {
                    self.err(i.span.start, "LYNRS012", "a list has numbers for its places, not a text key: a map (`BTreeMap<String, ...>`) has keys");
                }
                let x = self.place(x, d);
                let i = self.js(i);
                format!("{}[{}]", x, i)
            }
            Kind::Paren(x) | Kind::Unary(_, x) | Kind::Ref(_, x) => self.place(x, d),
            _ => match self.sc.decls[d].kind {
                DeclKind::State => format!("__s.{}", self.sc.decls[d].name),
                _ => self.sc.decls[d].js.clone(),
            },
        }
    }

    fn check_types(&mut self, want: &Ty, got: &Ty, name: &str, v: &Expr) {
        let word = |t: &Ty| match t {
            Ty::Int(..) => Some("a whole number"),
            Ty::Float => Some("a number"),
            Ty::Bool => Some("a bool"),
            Ty::Str => Some("a string"),
            _ => None,
        };
        let (Some(w), Some(g)) = (word(want), word(got)) else { return };
        let number = |t: &Ty| t.is_num();
        if w == g || (number(want) && number(got) && !(matches!(want, Ty::Int(..)) && *got == Ty::Float)) {
            return;
        }
        let hint = match (want, got) {
            (Ty::Int(..), Ty::Str) => ": parse_int(...) reads one",
            (Ty::Float, Ty::Str) => ": parse_float(...) reads one",
            (Ty::Str, _) => ": .to_string() or format!() writes one",
            _ => "",
        };
        self.err(v.span.start, "LYNRS012", format!("`{}` is {}, and this is {}{}", name, w, g, hint));
    }

    /// `target op= v` as the new value.
    fn arith(&mut self, op: &'static str, place: &str, target: &'a Expr, v: &'a Expr) -> String {
        if op == "=" {
            return self.js(v);
        }
        let t = self.sc.ty(target);
        let vt = self.sc.ty(v);
        let b = self.js(v);
        let op: &'static str = match op {
            "+=" => "+",
            "-=" => "-",
            "*=" => "*",
            "/=" => "/",
            "%=" => "%",
            "&=" if t == Ty::Bool => return format!("({} && {})", place, b),
            "|=" if t == Ty::Bool => return format!("({} || {})", place, b),
            _ => return self.err(target.span.start, "LYNRS012", format!("the browser can't run `{}`", op)),
        };
        self.binary_js(op, place.to_string(), &t, b, &vt, target.span.start)
    }

    /// `x.push(v)` and the like, as `x = ...`. With `ask`, only whether it is one.
    fn change(&mut self, recv: &'a Expr, name: &str, args: &'a [Expr], e: &'a Expr, ask: bool) -> Option<String> {
        let known = matches!(name, "push" | "push_str" | "pop" | "clear" | "remove" | "insert" | "retain" | "truncate" | "reverse" | "sort" | "extend" | "toggle" | "push_back" | "push_front");
        let (n, at) = root_name(recv)?;
        let d = self.sc.resolve(n, at)?;
        let state = self.sc.decls[d].kind == DeclKind::State;
        let writes = self.sc.decls[d].writes.contains(&e.span.start) || known && (state || self.inline);
        if !writes || matches!(self.sc.decls[d].ty, Ty::Event) {
            return None;
        }
        if ask {
            return Some(String::new());
        }
        if !self.inline && !self.sc.decls[d].needed {
            return Some(String::new());
        }
        let n = n.to_string();
        if state && !self.handler {
            return Some(self.err(e.span.start, "LYNRS012", format!("`{}` is a state: it changes in an event handler, not while the component renders", n)));
        }
        if !known {
            return Some(if self.inline {
                self.err(e.span.start, "LYNRS012", format!("the browser can't run .{}()", name))
            } else {
                self.unfollowed(&n, e.span.start)
            });
        }
        if !state && !self.inline && !matches!(recv.bare().kind, Kind::Path(_)) {
            return Some(self.unfollowed(&n, e.span.start));
        }
        if self.handler && !state && self.body_decls.contains(&d) {
            return Some(self.err(e.span.start, "LYNRS012", format!("`{}` is computed again each time the component renders, so a handler can't keep a value in it: make it a state", n)));
        }
        let was = self.own(d);
        let place = self.place(recv, d);
        let t = self.sc.ty(recv);
        if state {
            self.read(What::State(d), at);
        }
        let list: Vec<String> = args.iter().map(|a| self.js(a)).collect();
        let a = |i: usize| list.get(i).cloned().unwrap_or_else(|| "null".into());
        let value = match (name, &t) {
            ("push", Ty::Str) | ("push_str", _) => format!("({} + {})", place, a(0)),
            ("push", Ty::Unknown) => self.err(recv.span.start, "LYNRS012", format!("the compiler can't tell whether `{}` is a list or a string: declare its type", n)),
            ("push" | "push_back", _) => format!("[...{}, {}]", place, a(0)),
            ("push_front", _) => format!("[{}, ...{}]", a(0), place),
            ("pop", Ty::List(_)) => format!("{}.slice(0, -1)", place),
            ("clear", Ty::Str) => "\"\"".into(),
            ("clear", Ty::List(_)) => "[]".into(),
            ("remove", Ty::List(_)) => format!("{}({}, {})", self.helper("rs_remove"), place, a(0)),
            ("insert", Ty::List(_)) => format!("{}({}, {}, {})", self.helper("rs_insert"), place, a(0), a(1)),
            ("clear", Ty::Map(_)) => "{}".into(),
            ("remove", Ty::Map(_)) => format!("{}({}, {})", self.helper("rs_map_del"), place, a(0)),
            ("insert", Ty::Map(_)) => format!("{}({}, {}, {})", self.helper("rs_map_set"), place, a(0), a(1)),
            ("retain", Ty::List(_)) => format!("{}.filter({})", place, a(0)),
            ("truncate", Ty::List(_)) => format!("{}.slice(0, {})", place, a(0)),
            ("reverse", Ty::List(_)) => format!("[...{}].reverse()", place),
            ("sort", Ty::List(i)) if i.plain() => format!("{}({})", self.helper("rs_sort"), place),
            ("extend", Ty::List(_)) => format!("[...{}, ...{}]", place, a(0)),
            _ => self.err(e.span.start, "LYNRS012", format!("the browser can't run .{}() on this: give `{}` a whole value with `=`", name, n)),
        };
        self.owners = was;
        if !state {
            let all: Vec<&'a Expr> = args.iter().collect();
            let call = format!(".{}", name);
            let sym = self.changed(d, &all, &|t, given| format!("{{ let mut __t = {}; __t{}({}); __t }}", t, call, given.join(", ")));
            self.version(d, sym);
        }
        let value = if state { value } else { self.guarded(vec![d], value) };
        Some(format!("{} = {}; ", place, value))
    }

    // --- returns ------------------------------------------------------------------------------------------------------

    fn ret(&mut self, e: Option<&'a Expr>, pos: usize) -> String {
        let is_static = self.certain && !e.is_some_and(|e| self.changes_shape(e));
        if !self.certain {
            self.barrier = true;
        }
        let js = match self.mode {
            Mode::Derived => {
                if let Some(e) = e {
                    if is_static {
                        self.in_body = false;
                        self.static_markup(e);
                        self.in_body = true;
                    } else {
                        self.dynamic_returns = true;
                        if self.root_block.is_none() {
                            self.root_block = Some(self.n_block);
                            self.n_block += 1;
                        }
                        let id = self.root_block.unwrap();
                        self.out.plan.blocks.insert(e.id, id);
                    }
                }
                let seen: Vec<String> = (0..self.sc.decls.len())
                    .filter(|d| {
                        let x = &self.sc.decls[*d];
                        x.needed && x.kind != DeclKind::State && self.body_decls.contains(d) && pos >= x.after && pos < x.scope_end
                    })
                    .map(|d| self.sc.decls[d].js.clone())
                    .collect();
                format!("return {{ {} }}; ", seen.join(", "))
            }
            Mode::Render => {
                if is_static || e.is_none() {
                    "return null; ".into()
                } else {
                    let js = self.js(e.unwrap());
                    format!("return {}; ", js)
                }
            }
            Mode::Page(_) => "return __t; ".into(),
        };
        self.pc = FALSE;
        js
    }

    /// Whether which markup this gives depends on state.
    fn changes_shape(&self, e: &Expr) -> bool {
        match &e.kind {
            Kind::Jsx(x) => x.fragment && false,
            Kind::Paren(x) => self.changes_shape(x),
            Kind::Block(b) => match b.only() {
                Some(x) => self.changes_shape(x),
                None => self.sc.dynamic(e),
            },
            Kind::If(c, a, o) => {
                self.sc.dynamic(c)
                    || a.only().map_or(true, |x| self.changes_shape(x))
                    || o.as_ref().is_some_and(|o| self.changes_shape(o))
            }
            Kind::Match(s, arms) => {
                self.sc.dynamic(s) || arms.iter().any(|a| a.guard.as_ref().is_some_and(|g| self.sc.dynamic(g)) || self.changes_shape(&a.body))
            }
            Kind::Ternary(c, a, b) => self.sc.dynamic(c) || self.changes_shape(a) || self.changes_shape(b),
            _ => self.sc.dynamic(e),
        }
    }

    // --- markup the server renders ------------------------------------------------------------------------------------

    /// Markup that is the server's, with places in it that change.
    fn static_markup(&mut self, e: &'a Expr) {
        match &e.kind {
            Kind::Jsx(el) => self.static_element(el),
            Kind::Paren(x) => self.static_markup(x),
            Kind::Block(b) if b.only().is_some() => self.static_markup(b.only().unwrap()),
            Kind::If(c, a, o) if !self.sc.dynamic(c) && a.only().is_some() => {
                let wraps = self.wraps.len();
                let (_, f) = self.cond(c);
                let pc = self.pc;
                self.pc = self.facts.bdd.and(pc, f);
                self.static_child(a.only().unwrap());
                self.wraps.truncate(wraps);
                let nf = self.facts.bdd.not(f);
                self.pc = self.facts.bdd.and(pc, nf);
                if let Some(o) = o {
                    self.static_child(o);
                }
                self.pc = pc;
            }
            Kind::Ternary(c, a, b) if !self.sc.dynamic(c) => {
                let (_, f) = self.cond(c);
                let pc = self.pc;
                self.pc = self.facts.bdd.and(pc, f);
                self.static_child(a);
                let nf = self.facts.bdd.not(f);
                self.pc = self.facts.bdd.and(pc, nf);
                self.static_child(b);
                self.pc = pc;
            }
            Kind::Binary("&&", a, b) if !self.sc.dynamic(a) => {
                let (_, f) = self.cond(a);
                let pc = self.pc;
                self.pc = self.facts.bdd.and(pc, f);
                self.static_child(b);
                self.pc = pc;
            }
            Kind::Match(s, arms) if !self.sc.dynamic(s) && arms.iter().all(|a| !a.guard.as_ref().is_some_and(|g| self.sc.dynamic(g))) => {
                let pc = self.pc;
                let mut rest = pc;
                for (i, a) in arms.iter().enumerate() {
                    let wraps = self.wraps.len();
                    self.pc = rest;
                    let (_, f) = self.arm_test(a, s, None, i + 1 == arms.len() && a.guard.is_none());
                    self.pc = self.facts.bdd.and(rest, f);
                    self.static_child(&a.body);
                    self.wraps.truncate(wraps);
                    let nf = self.facts.bdd.not(f);
                    rest = self.facts.bdd.and(rest, nf);
                }
                self.pc = pc;
            }
            _ => {}
        }
    }

    fn static_child(&mut self, e: &'a Expr) {
        if !self.sc.dynamic(e) {
            return;
        }
        if e.has_markup() && self.server_shape(e) {
            return self.static_markup(e);
        }
        let t = self.sc.ty(e);
        let text = !e.has_markup() && (t.plain() || matches!(&t, Ty::Opt(x) if x.plain()) || t == Ty::Json);
        let js = self.root_fn(|em| em.child_js(e));
        if text {
            let id = self.n_text;
            self.n_text += 1;
            self.out.plan.texts.insert(e.id, id);
            self.texts.push(format!("    {}: {}", id, js));
        } else {
            let id = self.n_block;
            self.n_block += 1;
            self.out.plan.blocks.insert(e.id, id);
            self.blocks.push((id, js));
            self.out.features.blocks = true;
        }
    }

    /// Whether the server alone decides which markup this is.
    fn server_shape(&self, e: &Expr) -> bool {
        match &e.kind {
            Kind::Jsx(_) => true,
            Kind::Paren(x) => self.server_shape(x),
            Kind::Block(b) => b.only().is_some_and(|x| self.server_shape(x)),
            Kind::If(c, a, _) => !self.sc.dynamic(c) && a.only().is_some(),
            Kind::Ternary(c, ..) | Kind::Binary("&&", c, _) => !self.sc.dynamic(c),
            Kind::Match(s, arms) => !self.sc.dynamic(s) && arms.iter().all(|a| !a.guard.as_ref().is_some_and(|g| self.sc.dynamic(g))),
            _ => false,
        }
    }

    /// `(__s, __p) => value`, with the locals it reads.
    fn root_fn(&mut self, f: impl FnOnce(&mut Self) -> String) -> String {
        let temps = std::mem::take(&mut self.temps);
        let used = std::mem::take(&mut self.used);
        let js = f(self);
        let temps = std::mem::replace(&mut self.temps, temps);
        let used = std::mem::replace(&mut self.used, used);
        let locals = self.derived_names(&used);
        if temps.is_empty() && locals.is_empty() {
            format!("(__s, __p) => ({})", js)
        } else {
            format!("(__s, __p) => {{ {}{}return {}; }}", declare(&temps), locals, js)
        }
    }

    fn derived_names(&self, used: &BTreeSet<usize>) -> String {
        if used.is_empty() {
            return String::new();
        }
        let names: Vec<&str> = used.iter().map(|d| self.sc.decls[*d].js.as_str()).collect();
        format!("const {{ {} }} = __derived(__s, __p); ", names.join(", "))
    }

    fn static_element(&mut self, el: &'a Element) {
        if el.component {
            return self.static_component(el);
        }
        let pc = self.pc;
        if let Some(f) = self.permission(el) {
            self.pc = self.facts.bdd.and(pc, f.1);
        }
        let mut id = None;
        for a in &el.attrs {
            let AttrValue::Expr(e) = &a.value else { continue };
            if matches!(a.name.as_str(), "permission" | "key") {
                continue;
            }
            if !a.is_event() && !self.sc.dynamic(e) {
                continue;
            }
            let n = *id.get_or_insert_with(|| {
                self.n_el += 1;
                self.n_el - 1
            });
            if a.is_event() {
                let js = self.event(a, e);
                self.events.push(format!("    {{ el: {}, event: {}, fn: {} }}", n, js_str(&dom_event(&a.name)), js));
            } else {
                let js = self.root_fn(|em| em.attr_js(e));
                self.attrs.push(format!("    {{ el: {}, attr: {}, fn: {} }}", n, js_str(&a.name), js));
            }
        }
        if let Some(n) = id {
            self.out.plan.elements.insert(el.span.start, n);
        }
        for c in &el.children {
            match c {
                Child::Expr(e) => self.static_child(e),
                Child::Element(x) => self.static_element(x),
                Child::Text(..) => {}
            }
        }
        self.pc = pc;
    }

    fn static_component(&mut self, el: &'a Element) {
        for a in &el.attrs {
            let AttrValue::Expr(e) = &a.value else { continue };
            if a.is_event() {
                self.err(a.span.start, "LYNRS013", format!("a component can't be given an event handler: put the state and the handler in {}", el.tag));
            } else if self.sc.dynamic(e) {
                self.err(a.span.start, "LYNRS013", format!("<{}> is rendered by the server, so what it is given can't change with state: give it a state of its own, or write its markup here", el.tag));
            }
        }
        let closed = self.known.comps.get(&el.tag).is_none_or(|c| c.closed);
        let before = (self.n_el, self.n_text, self.n_block);
        for c in &el.children {
            match c {
                Child::Expr(e) => self.static_child(e),
                Child::Element(x) => self.static_element(x),
                Child::Text(..) => {}
            }
        }
        if closed && before != (self.n_el, self.n_text, self.n_block) {
            self.err(el.span.start, "LYNRS013", format!("<{}> has state of its own (or hands its children on), so markup inside it can't change with the state here: put the state in a component inside it", el.tag));
        }
    }

    /// `permission="key"` on an element.
    fn permission(&mut self, el: &Element) -> Option<(String, F)> {
        let a = el.attr("permission")?;
        let text = match &a.value {
            AttrValue::Str(s) => js_str(s),
            _ => {
                self.err(a.span.start, "LYNRS004", "permission is a key in quotes: permission=\"tasks.edit\"");
                return None;
            }
        };
        let text = format!("lyn::rt::is_allowed({})", text);
        Some(self.server_cond(text.clone(), text, a.span.start))
    }

    /// What `runtime/call.js` needs of a `call()`.
    fn call_spec(&mut self, i: usize) {
        self.out.features.call = true;
        let (slots, method, target, options) = {
            let c = &self.sc.calls[i];
            (c.slots.clone(), c.method, c.target, c.options.clone())
        };
        let vars: Vec<String> = slots.iter().filter(|s| s.0 != "run").map(|s| format!("{}: {}", s.0, js_str(&self.sc.decls[s.1].name))).collect();
        let mut parts = vec![format!("vars: {{ {} }}", vars.join(", "))];
        let value = |em: &mut Self, e: &'a Expr| {
            em.in_body = false;
            let js = em.run_later(|em| em.root_fn(|em| em.js(e)));
            em.in_body = true;
            js
        };
        let mut lazy = !matches!(method, "" | "get");
        if method.is_empty() {
            let Kind::Closure(ps, body) = &target.kind else { return };
            lazy = !ps.is_empty();
            let js = self.later_fn("__s, __p", ps, body);
            parts.push(format!("fn: {}", js));
        } else {
            let js = value(self, target);
            parts.push(format!("url: {}", js));
            parts.push(format!("method: () => {}", js_str(&method.to_uppercase())));
            let headers: Vec<String> = options.iter().filter(|o| o.0 == "header").map(|o| {
                let (n, v) = (value(self, &o.1[0]), value(self, &o.1[1]));
                format!("[({})(__s, __p)]: ({})(__s, __p)", n, v)
            }).collect();
            if !headers.is_empty() {
                parts.push(format!("headers: (__s, __p) => ({{ {} }})", headers.join(", ")));
            }
            for o in options.iter().filter(|o| matches!(o.0, "body" | "credentials")) {
                let v = value(self, &o.1[0]);
                parts.push(format!("{}: {}", o.0, v));
            }
        }
        let mut when = match options.iter().find(|o| o.0 == "lazy") {
            Some((_, [])) => "true".to_string(),
            Some((_, [e, ..])) => format!("({})(__s, __p)", value(self, e)),
            None => lazy.to_string(),
        };
        let pc = self.pc;
        let here = self.facts.bdd.project(pc);
        if here != TRUE {
            // Only a visitor who comes to the call makes it
            when = format!("!{} || {}", self.answer_js(here), when);
        }
        if when != "false" {
            parts.push(format!("lazy: (__s, __p) => {}", when));
        }
        self.calls.push(format!("    {{ {} }}", parts.join(", ")));
    }

    /// `async (__s, __p, a) => { ... }`: a closure that runs with the state as it is then.
    fn later_fn(&mut self, before: &str, ps: &'a [Pat], body: &'a Expr) -> String {
        let used = std::mem::take(&mut self.used);
        let in_body = std::mem::replace(&mut self.in_body, false);
        let temps = std::mem::take(&mut self.temps);
        let awaits = std::mem::take(&mut self.awaits);
        let was = std::mem::replace(&mut self.owners, vec![None]);
        let (params, code) = self.run_later(|em| (ps.iter().map(|p| em.param(p)).collect::<Vec<_>>(), em.body_of(body)));
        self.owners = was;
        let temps = std::mem::replace(&mut self.temps, temps);
        self.awaits = awaits;
        self.in_body = in_body;
        let used = std::mem::replace(&mut self.used, used);
        let locals = self.derived_names(&used);
        let list: String = params.iter().map(|p| format!(", {}", p)).collect();
        format!("async ({}{}) => {{ {}{}{}}}", before, list, declare(&temps), locals, code)
    }

    /// An event handler: `(__s, __p, e) => { ... }`
    fn event(&mut self, a: &'a Attr, e: &'a Expr) -> String {
        let used = std::mem::take(&mut self.used);
        let body = std::mem::replace(&mut self.in_body, false);
        let temps = std::mem::take(&mut self.temps);
        let awaits = std::mem::take(&mut self.awaits);
        let was = std::mem::replace(&mut self.owners, vec![None]);
        let (param, code) = self.run_later(|em| match &e.bare().kind {
            Kind::Closure(ps, b) => {
                if ps.len() > 1 {
                    em.err(e.span.start, "LYNRS012", "an event handler has one parameter, the event");
                }
                let p = ps.first().map(|p| em.param(p)).unwrap_or_else(|| "__e".into());
                (p, em.body_of(b))
            }
            Kind::Path(_) => {
                let d = e.name().and_then(|n| em.sc.resolve(n, e.bare().span.start));
                match d {
                    Some(d) if em.sc.decls[d].closure.is_some() => {
                        let js = em.name_js(d, e.span.start);
                        let wait = if em.async_closures.contains(&d) { "await " } else { "" };
                        em.awaits |= !wait.is_empty();
                        ("__e".into(), format!("{}{}(__e); ", wait, js))
                    }
                    Some(d) if em.sc.decls[d].kind == DeclKind::Runner => ("__e".into(), format!("__s.__call({}); ", em.sc.decls[d].runner)),
                    _ => ("__e".into(), em.err(e.span.start, "LYNRS012", format!("{} needs a closure: {}={{|| ...}}", a.name, a.name))),
                }
            }
            _ => ("__e".into(), em.err(e.span.start, "LYNRS012", format!("{} needs a closure: {}={{|| ...}}", a.name, a.name))),
        });
        self.owners = was;
        let temps = std::mem::replace(&mut self.temps, temps);
        let is_async = std::mem::replace(&mut self.awaits, awaits);
        self.in_body = body;
        let used = std::mem::replace(&mut self.used, used);
        let locals = self.derived_names(&used);
        format!("{}(__s, __p, {}) => {{ {}{}{}}}", if is_async { "async " } else { "" }, param, declare(&temps), locals, code)
    }

    // --- markup the browser renders -----------------------------------------------------------------------------------

    fn element_js(&mut self, el: &'a Element) -> String {
        self.out.features.blocks = true;
        if el.component {
            return self.err(el.span.start, "LYNRS013", format!("<{}> is in markup the browser renders again when the state changes, and components are rendered by the server: write its markup here, or keep <{}> where it always is and put the `if` inside it", el.tag, el.tag));
        }
        let perm = self.permission(el);
        let pc = self.pc;
        if let Some((_, f)) = &perm {
            self.pc = self.facts.bdd.and(pc, *f);
        }
        let mut parts = Vec::new();
        if !el.fragment {
            parts.push(js_str(&el.tag));
            let mut attrs = Vec::new();
            for a in &el.attrs {
                if a.name == "permission" {
                    continue;
                }
                let v = match &a.value {
                    AttrValue::True => "true".into(),
                    AttrValue::Str(s) => js_str(s),
                    AttrValue::Expr(e) if a.is_event() => self.event(a, e),
                    AttrValue::Expr(e) => self.attr_js(e),
                };
                attrs.push(format!("{}: {}", js_str(&a.name), v));
            }
            parts.push(if attrs.is_empty() { "null".into() } else { format!("{{ {} }}", attrs.join(", ")) });
        }
        for c in &el.children {
            parts.push(match c {
                Child::Text(t, _) => js_str(t),
                Child::Element(x) => self.element_js(x),
                Child::Expr(e) => self.child_js(e),
            });
        }
        self.pc = pc;
        let js = format!("__pe.{}({})", if el.fragment { "frag" } else { "h" }, parts.join(", "));
        match perm {
            Some((c, _)) => format!("({} ? {} : null)", c, js),
            None => js,
        }
    }

    /// `{expr}` between tags: shown as the server shows it.
    fn child_js(&mut self, e: &'a Expr) -> String {
        match &e.kind {
            Kind::Paren(x) => return self.child_js(x),
            Kind::Block(b) if b.only().is_some() => return self.child_js(b.only().unwrap()),
            Kind::If(c, a, o) if a.only().is_some() => {
                return self.choose(c, |em| em.child_js(a.only().unwrap()), |em| o.as_ref().map_or("null".into(), |o| em.child_js(o)));
            }
            Kind::Ternary(c, a, b) => return self.choose(c, |em| em.child_js(a), |em| em.child_js(b)),
            Kind::Binary("&&", a, b) if b.has_markup() => return self.choose(a, |em| em.child_js(b), |_| "null".into()),
            Kind::Match(..) => return self.match_js(e, &mut |em, x| em.child_js(x)).0,
            Kind::Jsx(el) => return self.element_js(el),
            _ => {}
        }
        let t = self.sc.ty(e);
        let js = self.js(e);
        match &t {
            Ty::Str | Ty::Int(..) | Ty::Node | Ty::Char | Ty::Enum(_) => js,
            Ty::Bool => format!("({}, null)", js),
            Ty::Float => format!("{}({}, 1)", self.helper("rs_disp"), js),
            Ty::List(i) | Ty::Iter(i) | Ty::Opt(i) if **i == Ty::Node => js,
            Ty::List(i) | Ty::Iter(i) | Ty::Opt(i) if **i == Ty::Float => format!("{}({}, 1)", self.helper("rs_text"), js),
            _ if e.has_markup() => js,
            _ => format!("{}({})", self.helper("rs_text"), js),
        }
    }

    fn attr_js(&mut self, e: &'a Expr) -> String {
        let t = self.sc.ty(e);
        let js = self.js(e);
        match t {
            Ty::Str | Ty::Int(..) | Ty::Bool | Ty::Char | Ty::Enum(_) => js,
            _ if matches!(e.kind, Kind::Object(_)) => js,
            _ => format!("{}({})", self.helper("rs_attr"), js),
        }
    }

    fn choose(&mut self, c: &'a Expr, yes: impl FnOnce(&mut Self) -> String, no: impl FnOnce(&mut Self) -> String) -> String {
        let wraps = self.wraps.len();
        let (js, f) = self.cond(c);
        let pc = self.pc;
        self.pc = self.facts.bdd.and(pc, f);
        let a = yes(self);
        self.wraps.truncate(wraps);
        let nf = self.facts.bdd.not(f);
        self.pc = self.facts.bdd.and(pc, nf);
        let b = no(self);
        self.pc = pc;
        format!("({} ? {} : {})", js, a, b)
    }

    // --- values from the server ---------------------------------------------------------------------------------------

    /// The Rust of an expression the server can evaluate at `self.point`, with the last place its names are known.
    fn rust_of(&self, e: &Expr) -> Option<(String, String, usize)> {
        let (text, wraps, key, until) = self.rust_parts(e)?;
        Some((self.wrapped(text, &wraps), key, until))
    }

    fn rust_parts(&self, e: &Expr) -> Option<(String, BTreeSet<usize>, String, usize)> {
        self.rust_parts_but(e, &BTreeSet::new())
    }

    /// The same when the names in `but` are given their values.
    fn rust_parts_but(&self, e: &Expr, but: &BTreeSet<usize>) -> Option<(String, BTreeSet<usize>, String, usize)> {
        // (a function isn't a value that can be sent)
        if matches!(e.bare().kind, Kind::Closure(..)) {
            return None;
        }
        if e.has_markup() || self.sc.reads(e).iter().any(|d| self.sc.decls[*d].dynamic && !but.contains(d) && !self.own_name(*d, e)) {
            return None;
        }
        let bad = e.any(&mut |x| {
            matches!(x.kind, Kind::Return(_) | Kind::Try(_) | Kind::Break(_) | Kind::Continue | Kind::Ternary(..) | Kind::Object(_) | Kind::Assign(..) | Kind::Let(..))
                || matches!(&x.kind, Kind::Macro(n, _) if n == "cx")
                // (the browser's own, which the server doesn't have)
                || matches!(&x.kind, Kind::Path(p) if p.len() == 1 && matches!(p[0].as_str(), "window" | "document") && self.sc.resolve(&p[0], x.span.start).is_none())
        });
        if bad || (self.handler && self.calls_out(e)) {
            return None;
        }
        let mut ok = true;
        let mut wraps: BTreeSet<usize> = BTreeSet::new();
        let mut until = usize::MAX;
        let mut names: Vec<(usize, String, String)> = Vec::new();
        each_name(e, &mut |n, pos| {
            let Some(d) = self.sc.resolve(n, pos) else { return };
            let x = &self.sc.decls[d];
            if x.after >= e.span.start && x.scope_end <= e.span.end || but.contains(&d) {
                return; // its own
            }
            let writes = x.writes.iter().filter(|w| **w < pos).count();
            names.push((pos, n.to_string(), format!("{}${}.{}", n, d, writes)));
            if self.sc.resolve(n, self.point) == Some(d) {
                until = until.min(x.scope_end);
                return;
            }
            match self.wraps.iter().position(|w| w.from <= d && d < w.to) {
                Some(w) => {
                    wraps.insert(w);
                }
                None => ok = false,
            }
        });
        if !ok {
            return None;
        }
        // (the server uses the value again after this)
        let text = one_line(&self.src[e.span.start..e.span.end]).replace(".into_iter()", ".clone().into_iter()");
        // (the same source with each name replaced by which one it is)
        let mut key = String::new();
        let mut at = e.span.start;
        names.sort();
        names.dedup();
        for (pos, n, id) in names {
            if pos >= at && self.src[pos..].starts_with(&n) {
                key.push_str(&self.src[at..pos]);
                key.push_str(&id);
                at = pos + n.len();
            } else {
                key.push_str(&format!("/*{}*/", id));
            }
        }
        key.push_str(&self.src[at..e.span.end]);
        let key: String = one_line(&key).split_whitespace().collect::<Vec<_>>().join(" ");
        Some((text, wraps, key, until))
    }

    fn own_name(&self, d: usize, e: &Expr) -> bool {
        self.sc.decls[d].after >= e.span.start && self.sc.decls[d].scope_end <= e.span.end
    }

    /// Server code inside the patterns whose names it reads.
    fn wrapped(&self, text: String, on: &BTreeSet<usize>) -> String {
        let mut out = text;
        for w in on.iter().rev() {
            let w = &self.wraps[*w];
            out = format!("match {} {{ {} => {{ {} }}, _ => return Default::default() }}", w.subject, w.pat, out);
        }
        out
    }

    /// Whether a handler's expression calls a function: that call is made when the handler runs, not while the page is
    /// rendered.
    fn calls_out(&self, e: &Expr) -> bool {
        const PURE: &[&str] = &["Some", "Ok", "Err", "max", "min", "len", "parse_int", "parse_float", "number_format", "ucfirst", "url_encode", "filter", "map", "cx"];
        e.any(&mut |x| match &x.kind {
            Kind::Call(f, _) => match &f.kind {
                Kind::Path(p) if p.len() == 1 => self.sc.resolve(&p[0], f.span.start).is_some() || self.known.fns.contains_key(&p[0]) || !PURE.contains(&p[0].as_str()),
                Kind::Path(p) => !matches!(p[p.len() - 2].as_str(), "String" | "Vec" | "cmp"),
                _ => true,
            },
            _ => false,
        })
    }

    fn read(&mut self, what: What, pos: usize) {
        for owner in self.owners.clone() {
            self.facts.reads.push(Read { what, when: self.pc, owner, pos });
        }
    }

    /// Whether the server comes to this place, with the state as it is at first. Where it doesn't, the browser may.
    fn reached(&mut self) -> bool {
        self.certain && !self.handler && !self.each && self.facts.bdd.project(self.pc) == self.pc
    }

    fn op(&mut self, cond: bool, k: usize, text: String, at: usize) {
        let when = self.pc;
        let risky = cond && !text.starts_with("lyn::rt::is_allowed(") && !self.reached();
        for i in 0..self.ops.len() {
            if self.ops[i].point == self.point && self.ops[i].cond == cond && self.ops[i].k == k {
                let w = self.ops[i].when;
                if self.facts.bdd.or(w, when) == w {
                    return;
                }
            }
        }
        self.ops.push(Op { point: self.point, cond, k, when, text, at, risky });
    }

    /// `__p.c3`: a condition the server decides.
    fn server_cond(&mut self, text: String, key: String, at: usize) -> (String, F) {
        let v = self.facts.atom(format!("server {}", key), true, None);
        self.op(true, v, text, at);
        (format!("__p.c{}", v), self.facts.bdd.lit(v))
    }

    /// `__p.v3`: a value the server computes for the browser.
    fn server_value(&mut self, e: &Expr) -> Option<String> {
        let mut e = e.bare();
        let t = self.sc.ty(e);
        let mut tail = "";
        if matches!(&t, Ty::Iter(i) if matches!(**i, Ty::Tuple(_))) && matches!(e.kind, Kind::Method(..)) {
            return None; // (of `enumerate()`: the list is sent, so only what is read of its items)
        }
        if matches!(t, Ty::Iter(_)) {
            while let Kind::Method(x, n, _, a) = &e.kind {
                if a.is_empty() && matches!(n.as_str(), "iter" | "into_iter" | "iter_mut") && matches!(self.sc.ty(x), Ty::List(_)) {
                    e = x.bare();
                } else {
                    break;
                }
            }
            if matches!(self.sc.ty(e), Ty::Iter(_)) {
                tail = ".collect::<Vec<_>>()";
            }
        }
        let (text, wraps, key, _) = self.rust_parts(e)?;
        let risky = !self.reached() && e.any(&mut |x| matches!(x.kind, Kind::Call(..) | Kind::Method(..) | Kind::Index(..) | Kind::Binary(..) | Kind::Macro(..)));
        let k = match self.value_keys.get(&key) {
            Some(k) => {
                self.values[*k].risky |= risky;
                *k
            }
            None => {
                self.values.push(Value { risky, need: Need::default() });
                self.value_keys.insert(key, self.values.len() - 1);
                self.values.len() - 1
            }
        };
        let text = format!("\u{2}lyn::rt::to_json(&({}{}))\u{3}", if tail.is_empty() { text.clone() } else { format!("({})", text) }, tail);
        let text = self.wrapped(text, &wraps);
        self.op(false, k, text, e.span.start);
        self.read(What::Value(k), e.span.start);
        self.from = Some(Origin { value: k, path: vec![], pair: false });
        if risky {
            let h = self.helper("rs_sent");
            return Some(format!("{}(__p.v{})", h, k));
        }
        Some(format!("__p.v{}", k))
    }

    /// What a local is after `x op= v` or `x.push(v)`.
    fn changed(&mut self, d: usize, by: &[&'a Expr], how: &dyn Fn(&str, &[String]) -> String) -> Sym {
        let mut all = vec![self.sym_of(d)];
        for e in by {
            let s = self.sym(e);
            all.push(s);
        }
        let ty = self.sc.decls[d].ty.clone();
        self.combine(all, &ty, how, &mut 64)
    }

    fn combine(&mut self, all: Vec<Rc<Sym>>, ty: &Ty, how: &dyn Fn(&str, &[String]) -> String, left: &mut usize) -> Sym {
        for i in 0..all.len() {
            let s = all[i].clone();
            let Sym::Ite(c, a, b) = &*s else { continue };
            if *left == 0 {
                return Sym::Mixed;
            }
            *left -= 1;
            let (mut yes, mut no) = (all.clone(), all);
            yes[i] = a.clone();
            no[i] = b.clone();
            let a = self.combine(yes, ty, how, left);
            let b = self.combine(no, ty, how, left);
            return (*self.facts.join(*c, &Rc::new(a), &Rc::new(b))).clone();
        }
        let mut texts = Vec::new();
        let mut until = usize::MAX;
        let mut found = [false; 3];
        for (i, s) in all.iter().enumerate() {
            match self.text_of(s, if i == 0 { ty } else { &Ty::Unknown }) {
                Ok((t, k, u)) => {
                    until = until.min(u);
                    texts.push((if i == 0 && !matches!(ty, Ty::Int(..) | Ty::Float | Ty::Bool) { format!("({}).clone()", t) } else { t }, k));
                }
                Err(Sym::State) => found[0] = true,
                Err(Sym::Item) => found[1] = true,
                Err(_) => found[2] = true,
            }
        }
        match found {
            [_, _, true] => Sym::Mixed,
            [true, _, _] => Sym::State,
            [_, true, _] => Sym::Item,
            _ => {
                let given: Vec<String> = texts[1..].iter().map(|t| t.0.clone()).collect();
                let keys: Vec<String> = texts[1..].iter().map(|t| t.1.clone()).collect();
                Sym::Server(how(&texts[0].0, &given), how(&texts[0].1, &keys), until)
            }
        }
    }

    // --- conditions ---------------------------------------------------------------------------------------------------

    /// The text of `e` with each name replaced by the value it has here.
    fn canon(&self, e: &Expr) -> String {
        let mut names: Vec<(usize, String, String)> = Vec::new();
        each_name(e, &mut |n, pos| {
            if let Some(d) = self.sc.resolve(n, pos) {
                let v = self.env.get(&d).map_or(0, |x| x.0);
                names.push((pos, n.to_string(), format!("{}${}.{}", n, d, v)));
            }
        });
        names.sort();
        names.dedup();
        let mut out = String::new();
        let mut at = e.span.start;
        for (pos, n, id) in names {
            if pos >= at && self.src[pos..].starts_with(&n) {
                out.push_str(&self.src[at..pos]);
                out.push_str(&id);
                at = pos + n.len();
            } else {
                out.push_str(&format!("/*{}*/", id));
            }
        }
        out.push_str(&self.src[at..e.span.end]);
        one_line(&out).split_whitespace().collect::<Vec<_>>().join(" ")
    }

    /// A condition: its JavaScript, and when it holds.
    fn cond(&mut self, e: &'a Expr) -> (String, F) {
        self.apart = false;
        self.from = None;
        let before = self.facts.reads.len();
        let (js, f) = self.cond_in(e);
        self.whole();
        // One that only looks at state's locals, and comes to what the server knows: its answer is enough
        let decided = self.facts.bdd.vars(f).iter().all(|v| self.facts.bdd.server[*v]);
        if decided && !self.handler && self.facts.reads.len() > before && !e.any(&mut |x| matches!(x.kind, Kind::Let(..) | Kind::Match(..) | Kind::Matches(..))) {
            self.facts.reads.truncate(before);
            return (self.answer_js(f), f);
        }
        (js, f)
    }

    /// A formula of the server's answers in JavaScript.
    fn answer_js(&self, f: F) -> String {
        self.facts.bdd.write(f, &answer)
    }

    fn cond_in(&mut self, e: &'a Expr) -> (String, F) {
        match &e.kind {
            Kind::Paren(x) => return self.cond(x),
            Kind::Bool(b) => return (b.to_string(), if *b { TRUE } else { FALSE }),
            Kind::Unary("!", x) if self.sc.ty(x) != Ty::Unknown && !matches!(self.sc.ty(x), Ty::Int(..)) || matches!(&e.kind, Kind::Unary("!", x) if matches!(x.bare().kind, Kind::Binary(..))) => {
                let Kind::Unary(_, x) = &e.kind else { unreachable!() };
                let (js, f) = self.cond(x);
                return (format!("!{}", js), self.facts.bdd.not(f));
            }
            Kind::Binary(op @ ("&&" | "||"), a, b) => {
                let (ja, fa) = self.cond(a);
                let pc = self.pc;
                let on = if *op == "&&" { fa } else { self.facts.bdd.not(fa) };
                self.pc = self.facts.bdd.and(pc, on);
                let (jb, fb) = self.cond(b);
                self.pc = pc;
                let f = if *op == "&&" { self.facts.bdd.and(fa, fb) } else { self.facts.bdd.or(fa, fb) };
                return (format!("({} {} {})", ja, op, jb), f);
            }
            Kind::Binary(op @ ("==" | "!="), a, b) if self.sc.ty(a) == Ty::Bool && self.sc.ty(b) == Ty::Bool && (self.sc.dynamic(e)) => {
                let (ja, fa) = self.cond(a);
                let (jb, fb) = self.cond(b);
                let nb = self.facts.bdd.not(fb);
                let f = if *op == "==" { self.facts.bdd.ite(fa, fb, nb) } else { self.facts.bdd.ite(fa, nb, fb) };
                return (format!("({} {}= {})", ja, op, jb), f);
            }
            Kind::If(c, a, Some(o)) if a.only().is_some() => {
                let wraps = self.wraps.len();
                let (jc, fc) = self.cond(c);
                let pc = self.pc;
                self.pc = self.facts.bdd.and(pc, fc);
                let (ja, fa) = self.cond(a.only().unwrap());
                self.wraps.truncate(wraps);
                let nc = self.facts.bdd.not(fc);
                self.pc = self.facts.bdd.and(pc, nc);
                let (jo, fo) = self.cond(o);
                self.pc = pc;
                return (format!("({} ? {} : {})", jc, ja, jo), self.facts.bdd.ite(fc, fa, fo));
            }
            Kind::Ternary(c, a, o) => {
                let (jc, fc) = self.cond(c);
                let pc = self.pc;
                self.pc = self.facts.bdd.and(pc, fc);
                let (ja, fa) = self.cond(a);
                let nc = self.facts.bdd.not(fc);
                self.pc = self.facts.bdd.and(pc, nc);
                let (jo, fo) = self.cond(o);
                self.pc = pc;
                return (format!("({} ? {} : {})", jc, ja, jo), self.facts.bdd.ite(fc, fa, fo));
            }
            Kind::Block(b) if b.only().is_some() => return self.cond(b.only().unwrap()),
            Kind::Match(..) if self.sc.dynamic(e) || self.rust_of(e).is_none() => {
                let (js, s) = self.match_js(e, &mut |em, x| em.cond(x).0);
                let _ = s;
                let f = self.fold_match_truth(e);
                return (js, f);
            }
            Kind::Let(p, v) => return self.let_cond(p, v, e.span.start),
            Kind::Matches(v, p, g) if self.sc.dynamic(e) || self.rust_of(e).is_none() => {
                let (js, f) = self.let_cond(p, v, e.span.start);
                let Some(g) = g else { return (js, f) };
                let pc = self.pc;
                self.pc = self.facts.bdd.and(pc, f);
                let (jg, fg) = self.cond(g);
                self.pc = pc;
                return (format!("({} && {})", js, jg), self.facts.bdd.and(f, fg));
            }
            _ => {}
        }
        if !self.sc.dynamic(e) {
            if let Some((text, key, _)) = self.rust_of(e) {
                let (js, f) = self.server_cond(text, key, e.span.start);
                if !self.handler && e.any(&mut |x| matches!(x.kind, Kind::Call(..) | Kind::Method(..))) && !self.said_wrapped(e) {
                    if let Some(v) = js.strip_prefix("__p.c").and_then(|v| v.parse().ok()) {
                        self.out.plan.asked.insert(e.id, v);
                    }
                }
                return (js, f);
            }
        }
        // A local that holds a condition
        if let Some(d) = self.local_of(e).filter(|_| e.name().is_some()).or_else(|| self.env_local(e)) {
            let js = self.name_js(d, e.span.start);
            let s = self.sym_of(d);
            let key = self.canon(e);
            let f = self.truth_of(&s, &key, e.span.start, &mut 0);
            let f = if self.handler { self.facts.bdd.project(f) } else { f };
            return (js, f);
        }
        if let Kind::Method(x, m, _, a) = &e.kind {
            if a.is_empty() && matches!(m.as_str(), "is_some" | "is_none") {
                let js = self.js_apart(x).0;
                let f = self.some_cond(x);
                return if m == "is_some" { (format!("({} != null)", js), f) } else { (format!("({} == null)", js), self.facts.bdd.not(f)) };
            }
        }
        let js = self.plain_js(e);
        let mut not = false;
        let mut key = self.canon(e);
        if let Kind::Binary(op @ ("==" | "!=" | "<" | ">" | "<=" | ">="), a, b) = &e.kind {
            for (x, y) in [(a, b), (b, a)] {
                if matches!(y.bare().kind, Kind::Path(ref p) if p.len() == 1 && p[0] == "None") && matches!(*op, "==" | "!=") {
                    let f = self.some_cond(x);
                    return (js, if *op == "!=" { f } else { self.facts.bdd.not(f) });
                }
            }
            // (the same comparison, written another way)
            let int = matches!((self.sc.ty(a), self.sc.ty(b)), (Ty::Int(..), Ty::Int(..)));
            let (ka, kb) = (self.canon(a), self.canon(b));
            (key, not) = match *op {
                "!=" => (format!("{} == {}", ka, kb), true),
                ">" => (format!("{} < {}", kb, ka), false),
                ">=" if int => (format!("{} < {}", ka, kb), true),
                "<=" if int => (format!("{} < {}", kb, ka), true),
                op => (format!("{} {} {}", ka, op, kb), false),
            };
        }
        let f = self.leaf_cond(e, &|t| if not { format!("!({})", t) } else { t.to_string() }, key);
        let f = if self.handler { self.facts.bdd.project(f) } else { f };
        (js, if not { self.facts.bdd.not(f) } else { f })
    }

    /// A name of a pattern or a closure that holds a condition.
    fn env_local(&self, e: &Expr) -> Option<usize> {
        let d = self.sc.resolve(e.name()?, e.bare().span.start)?;
        (self.env.contains_key(&d) && self.sc.decls[d].kind != DeclKind::State).then_some(d)
    }

    fn said_wrapped(&self, e: &Expr) -> bool {
        let mut w = false;
        each_name(e, &mut |n, p| {
            if let Some(d) = self.sc.resolve(n, p) {
                w |= self.sc.resolve(n, self.point) != Some(d);
            }
        });
        w
    }

    /// When a `match` of conditions holds.
    fn fold_match_truth(&mut self, e: &'a Expr) -> F {
        let key = self.canon(e);
        let s = self.sym(e);
        let vague = matches!(*s, Sym::Mixed).then_some(e.span.start);
        self.state_lit(key, vague)
    }

    /// `let PATTERN = value` as a condition: the test, with the names given their values.
    fn let_cond(&mut self, p: &'a Pat, v: &'a Expr, at: usize) -> (String, F) {
        if !self.sc.dynamic(v) && self.rust_of(v).is_some() {
            return self.server_let(p, v, at);
        }
        let ty = self.matched_ty(v);
        self.apart = true;
        let js = self.matched(v);
        self.apart = false;
        let from = self.from.take();
        self.bind_origin(p, from);
        let tmp = self.temp();
        let (test, binds) = self.pat_js(p, &tmp, &ty);
        let f = if irrefutable(p) { TRUE } else { self.pattern_atom(p, v) };
        let sym = self.known_of(v);
        self.bound(p, sym);
        let mut out = format!("({} = {}, {})", tmp, js, test);
        if !binds.is_empty() {
            out = format!("({} && ({}, true))", out, binds.join(", "));
        }
        (out, f)
    }

    /// The same for a value the server has: the browser gets the answer, and the names are read through the pattern.
    fn server_let(&mut self, p: &'a Pat, v: &'a Expr, _at: usize) -> (String, F) {
        let Some((text, key, _)) = self.rust_of(v) else {
            return (self.err(v.span.start, "LYNRS014", "the browser can't follow this pattern: give the value a name with `let` before it"), TRUE);
        };
        let place = matches!(v.bare().kind, Kind::Path(_) | Kind::Field(..) | Kind::Index(..)) && !matches!(v.kind, Kind::Ref(..));
        let small = |t: &Ty| matches!(t, Ty::Int(..) | Ty::Float | Ty::Bool | Ty::Char);
        let ty = self.sc.ty(v);
        let by_value = !place || small(&ty) || ty == Ty::Str || matches!(&ty, Ty::Opt(x) if small(x)) || matches!(&ty, Ty::Opt(x) if **x == Ty::Str && has_literal(p));
        let subject = if by_value { text } else { format!("&({})", text) };
        let pat = one_line(&self.src[p.span.start..p.span.end]);
        // (the names of the pattern are the source's, so they stay as they are)
        let from = {
            let mut names = Vec::new();
            p.names(&mut names);
            names.iter().filter_map(|(n, _)| self.decl_of(n, p.span)).collect::<Vec<_>>()
        };
        if let (Some(a), Some(b)) = (from.iter().min(), from.iter().max()) {
            self.wraps.push(Wrap { subject: subject.clone(), pat: pat.clone(), from: *a, to: *b + 1 });
        }
        if irrefutable(p) {
            return ("true".into(), TRUE);
        }
        let key = format!("{} is {}", key, pat);
        self.server_cond(format!("matches!({}, {})", subject, pat), key, v.span.start)
    }

    /// The name a pattern (or a part of one) declares.
    fn decl_of(&self, n: &str, part: Span) -> Option<usize> {
        let all = self.sc.by_name.get(n)?;
        all.iter().copied().filter(|d| self.sc.decls[*d].pos <= part.start && self.sc.decls[*d].after >= part.end).max_by_key(|d| self.sc.decls[*d].pos)
    }

    fn temp(&mut self) -> String {
        let t = format!("__m{}", self.facts.fresh());
        self.temps.push(t.clone());
        t
    }

    /// The test of a pattern, and what it gives its names.
    fn pat_js(&mut self, p: &'a Pat, v: &str, t: &Ty) -> (String, Vec<String>) {
        match &p.kind {
            PatKind::Wild | PatKind::Rest => ("true".into(), vec![]),
            PatKind::Bind(n, _, sub) => {
                let Some(d) = self.decl_of(n, p.span) else {
                    return (self.err(p.span.start, "LYNRS012", format!("`{}` can't be followed here", n)), vec![]);
                };
                let js = self.sc.decls[d].js.clone();
                if !self.temps.contains(&js) {
                    self.temps.push(js.clone());
                }
                let (test, mut binds) = match sub {
                    Some(s) => self.pat_js(s, v, t),
                    None => ("true".into(), vec![]),
                };
                binds.push(format!("{} = {}", js, v));
                (test, binds)
            }
            PatKind::Ref(x) => self.pat_js(x, v, t),
            PatKind::Lit(e) => {
                let l = self.js(e);
                (format!("{} === {}", v, l), vec![])
            }
            PatKind::Range(a, b, incl) => {
                let mut tests = Vec::new();
                if let Some(a) = a {
                    let a = self.js(a);
                    tests.push(format!("{} >= {}", v, a));
                }
                if let Some(b) = b {
                    let b = self.js(b);
                    tests.push(format!("{} {} {}", v, if *incl { "<=" } else { "<" }, b));
                }
                (format!("({})", tests.join(" && ")), vec![])
            }
            PatKind::Path(path) => {
                let n = path.last().unwrap();
                if n == "None" {
                    return (format!("{} == null", v), vec![]);
                }
                if path.len() > 1 && self.known.types.enums.contains_key(&path[path.len() - 2]) || matches!(t, Ty::Enum(_)) && path.len() > 1 {
                    return (format!("{} === {}", v, js_str(n)), vec![]);
                }
                (self.err(p.span.start, "LYNRS012", format!("the browser can't compare with `{}` in a pattern: compare with `==`", path.join("::"))), vec![])
            }
            PatKind::TupleStruct(path, _) if matches!(path.last().unwrap().as_str(), "Ok" | "Err") && !matches!(t, Ty::Result(_) | Ty::Unknown) => {
                let message = "this is no Result, so it has no Ok or Err: use the value. (In a handler `let x = save()` keeps the value, and an Err ends the handler there: `match save() { Ok(x) => ..., Err(e) => ... }` looks at both)";
                (self.err(p.span.start, "LYNRS012", message), vec![])
            }
            PatKind::TupleStruct(path, ps) => match (path.last().unwrap().as_str(), ps.as_slice()) {
                ("Some", [x]) => {
                    let inner = match t {
                        Ty::Opt(t) => (**t).clone(),
                        _ => Ty::Unknown,
                    };
                    let (test, binds) = self.pat_js(x, v, &inner);
                    (join_tests(format!("{} != null", v), test), binds)
                }
                ("Ok", [x]) => {
                    let (test, binds) = self.pat_js(x, &format!("{}.Ok", v), &Ty::Unknown);
                    (join_tests(format!("\"Ok\" in {}", v), test), binds)
                }
                ("Err", [x]) => {
                    let (test, binds) = self.pat_js(x, &format!("{}.Err", v), &Ty::Str);
                    (join_tests(format!("\"Err\" in {}", v), test), binds)
                }
                _ => (self.err(p.span.start, "LYNRS012", format!("the browser can't look into `{}`", path.join("::"))), vec![]),
            },
            PatKind::Tuple(ps) => {
                let mut all = ("true".to_string(), vec![]);
                for (i, x) in ps.iter().enumerate() {
                    let (test, binds) = self.pat_js(x, &format!("{}[{}]", v, i), &Ty::Unknown);
                    all.0 = join_tests(all.0, test);
                    all.1.extend(binds);
                }
                all
            }
            PatKind::Struct(_, fs) => {
                let mut all = ("true".to_string(), vec![]);
                for (n, x) in fs {
                    let (test, binds) = self.pat_js(x, &format!("{}.{}", v, n), &Ty::Unknown);
                    all.0 = join_tests(all.0, test);
                    all.1.extend(binds);
                }
                all
            }
            PatKind::Or(ps) => {
                let mut tests = Vec::new();
                for x in ps {
                    let (test, binds) = self.pat_js(x, v, t);
                    if !binds.is_empty() {
                        return (self.err(p.span.start, "LYNRS012", "the browser can't run a pattern with `|` that gives names: write one arm for each"), vec![]);
                    }
                    tests.push(test);
                }
                (format!("({})", tests.join(" || ")), vec![])
            }
            PatKind::Slice(ps) if ps.is_empty() => (format!("{}.length === 0", v), vec![]),
            PatKind::Slice(_) => (self.err(p.span.start, "LYNRS012", "the browser can't run this pattern: use .first(), .get(i) and .len()"), vec![]),
        }
    }

    // --- expressions --------------------------------------------------------------------------------------------------

    fn name_js(&mut self, d: usize, pos: usize) -> String {
        if self.sc.decls[d].kind == DeclKind::Runner {
            let n = self.sc.decls[d].name.clone();
            return self.err(pos, "LYNRS012", format!("`{}` starts a request: write onClick={{{}}} or call it in a handler", n, n));
        }
        if let Some(c) = self.sc.decls[d].closure.filter(|_| !self.sc.decls[d].needed) {
            let js = self.closure_let(d, c); // (it reads no state: written where it is used)
            return format!("({})", js);
        }
        if !self.sc.decls[d].dynamic && is_markup(&self.sc.decls[d].ty) && !self.inline_local(d) {
            // Markup the server has: written again when it is a local's, with one value
            if let Some(e) = self.sc.decls[d].init.filter(|_| self.sc.decls[d].writes.len() == 1) {
                return self.js(e);
            }
            let n = self.sc.decls[d].name.clone();
            return self.err(pos, "LYNRS013", format!("`{}` is markup the server rendered, and the browser renders what is around it again when the state changes: keep it where it always is, and put the `if` around other markup", n));
        }
        match self.sc.decls[d].kind {
            DeclKind::State => {
                self.read(What::State(d), pos);
                format!("__s.{}", self.sc.decls[d].name)
            }
            _ => {
                self.from = self.origins.get(&d).cloned();
                if self.body_decls.contains(&d) {
                    self.read(What::Local(d), pos);
                    if !self.in_body {
                        self.used.insert(d);
                    }
                }
                self.sc.decls[d].js.clone()
            }
        }
    }

    /// A local of a closure or a block the browser runs itself.
    fn inline_local(&self, d: usize) -> bool {
        self.sc.decls[d].kind == DeclKind::Bound || self.env.contains_key(&d)
    }

    pub fn js(&mut self, e: &'a Expr) -> String {
        self.value(e).0
    }

    /// All of a part is needed.
    fn need_all(&mut self, o: &Origin) {
        self.need_at(o).all = true;
    }

    fn need_at(&mut self, o: &Origin) -> &mut Need {
        let mut n = &mut self.values[o.value].need;
        for p in &o.path {
            n = n.fields.entry(p.clone()).or_default();
        }
        n
    }

    /// What was read last is needed whole.
    fn whole(&mut self) {
        if let Some(o) = self.from.take() {
            self.need_all(&o);
        }
    }

    /// The JavaScript of something that is taken apart, and the server value it is a part of.
    fn js_apart(&mut self, e: &'a Expr) -> (String, Option<Origin>) {
        self.apart = true;
        let js = self.js(e);
        self.apart = false;
        (js, self.from.take())
    }

    /// Gives the names of a pattern the parts they are of `from`.
    fn bind_origin(&mut self, p: &Pat, from: Option<Origin>) {
        let Some(o) = from else {
            let mut names = Vec::new();
            p.names(&mut names);
            for (n, _) in names {
                if let Some(d) = self.decl_of(&n, p.span) {
                    self.origins.remove(&d);
                }
            }
            return;
        };
        match &p.kind {
            PatKind::Wild | PatKind::Rest => {}
            PatKind::Bind(n, _, None) => {
                if let Some(d) = self.decl_of(n, p.span) {
                    self.origins.insert(d, o);
                }
            }
            PatKind::Ref(x) => self.bind_origin(x, Some(o)),
            PatKind::Path(path) if path.last().is_some_and(|n| n == "None") => {}
            PatKind::TupleStruct(path, ps) if path.last().is_some_and(|n| n == "Some") && ps.len() == 1 => self.bind_origin(&ps[0], Some(o)),
            PatKind::Tuple(ps) if o.pair && ps.len() == 2 => {
                self.bind_origin(&ps[0], None);
                self.bind_origin(&ps[1], Some(Origin { pair: false, ..o }));
            }
            PatKind::Struct(_, fs) if !o.pair => {
                for (n, x) in fs {
                    let mut f = o.clone();
                    f.path.push(n.clone());
                    self.need_at(&f);
                    self.bind_origin(x, Some(f));
                }
            }
            _ => {
                self.need_all(&o);
                self.bind_origin(p, None);
            }
        }
    }

    /// The JavaScript of a value, and what is known of it.
    fn value(&mut self, e: &'a Expr) -> (String, Rc<Sym>) {
        let apart = std::mem::take(&mut self.apart);
        self.from = None;
        let r = self.value_in(e);
        if !apart {
            self.whole();
        }
        r
    }

    /// The same value as `x`.
    fn through(&mut self, x: &'a Expr) -> (String, Rc<Sym>) {
        self.apart = true;
        self.value(x)
    }

    fn value_in(&mut self, e: &'a Expr) -> (String, Rc<Sym>) {
        if self.sc.ty(e) == Ty::Bool && !e.has_markup() {
            let (js, f) = self.cond(e);
            return (js, Rc::new(Sym::Bool(f)));
        }
        match &e.kind {
            Kind::Paren(x) => return self.through(x),
            Kind::Ref(_, x) => return self.through(x),
            Kind::Unary("*", x) => return self.through(x),
            Kind::Block(b) if b.only().is_some() => return self.through(b.only().unwrap()),
            Kind::Int(t) => {
                let n = t.parse::<i64>().ok();
                if n.is_none_or(|n| n.unsigned_abs() > 1 << 53) && !t.starts_with("0") {
                    return (self.err(e.span.start, "LYNRS012", "a browser's numbers are exact up to 2^53: this one isn't"), Rc::new(Sym::State));
                }
                return (t.clone(), Rc::new(Sym::Server(t.clone(), t.clone(), usize::MAX)));
            }
            Kind::Float(t) => return (t.clone(), Rc::new(Sym::Server(t.clone(), t.clone(), usize::MAX))),
            Kind::Str(s) => return (js_str(s), self.sym(e)),
            Kind::Char(c) => return (js_str(&c.to_string()), self.sym(e)),
            Kind::Path(p) if p.len() == 1 && p[0] == "None" => return ("null".into(), Rc::new(Sym::None)),
            Kind::Call(f, args) if args.len() == 1 && matches!(&f.kind, Kind::Path(p) if p.last().is_some_and(|n| n == "Some")) => {
                let (js, s) = self.through(&args[0]);
                return (js, Rc::new(Sym::Some(s)));
            }
            // `x.to_string()` of a string literal
            Kind::Method(x, m, _, a) if a.is_empty() && matches!(x.kind, Kind::Str(_)) && matches!(m.as_str(), "to_string" | "to_owned" | "into") => return (self.js(x), self.sym(e)),
            Kind::Call(f, args) if args.len() == 1 && matches!(args[0].kind, Kind::Str(_)) && matches!(&f.kind, Kind::Path(p) if p.len() == 2 && p[0] == "String" && p[1] == "from") => {
                return (self.js(&args[0]), self.sym(e));
            }
            _ => {}
        }
        if !self.sc.dynamic(e) && !constant(e) && !is_markup(&self.sc.ty(e)) {
            if let Some((text, key, until)) = self.rust_of(e) {
                if let Some(js) = self.server_value(e) {
                    return (js, Rc::new(Sym::Server(text, key, until)));
                }
            }
        }
        match &e.kind {
            Kind::If(c, a, o) => {
                let wraps = self.wraps.len();
                let (jc, f) = self.cond(c);
                let pc = self.pc;
                self.pc = self.facts.bdd.and(pc, f);
                let (ja, sa) = self.block_js(a);
                self.wraps.truncate(wraps);
                let nf = self.facts.bdd.not(f);
                self.pc = self.facts.bdd.and(pc, nf);
                let (jo, so) = o.as_ref().map_or(("null".into(), Rc::new(Sym::None)), |o| self.value(o));
                self.pc = pc;
                return (format!("({} ? {} : {})", jc, ja, jo), self.facts.join(f, &sa, &so));
            }
            Kind::Ternary(c, a, o) => {
                let (jc, f) = self.cond(c);
                let pc = self.pc;
                self.pc = self.facts.bdd.and(pc, f);
                let (ja, sa) = self.value(a);
                let nf = self.facts.bdd.not(f);
                self.pc = self.facts.bdd.and(pc, nf);
                let (jo, so) = self.value(o);
                self.pc = pc;
                return (format!("({} ? {} : {})", jc, ja, jo), self.facts.join(f, &sa, &so));
            }
            Kind::Match(..) => return self.match_js(e, &mut |em, x| em.js(x)),
            Kind::Block(b) => return self.block_js(b),
            Kind::Path(p) if p.len() == 1 => {
                if let Some(d) = self.sc.resolve(&p[0], e.span.start) {
                    let js = self.name_js(d, e.span.start);
                    let s = self.env.get(&d).map_or_else(|| Rc::new(Sym::State), |x| x.1.clone());
                    return (js, s);
                }
            }
            Kind::Method(x, m, _, a) if a.is_empty() && matches!(m.as_str(), "clone" | "as_ref" | "as_deref" | "to_owned") => {
                return self.through(x);
            }
            _ => {}
        }
        let js = self.plain_js(e);
        (js, self.sym(e))
    }

    fn block_js(&mut self, b: &'a Block) -> (String, Rc<Sym>) {
        if let Some(e) = b.only() {
            return self.value(e);
        }
        if !self.handler && b.stmts.iter().any(|s| matches!(&s.kind, StmtKind::Expr(e, _) if has_return(e))) {
            return (self.err(b.span.start, "LYNRS014", "a return inside an expression can't be followed: choose with `if` at the top of the component"), Rc::new(Sym::Mixed));
        }
        let was = std::mem::replace(&mut self.inline, true);
        let temps = std::mem::take(&mut self.temps);
        let awaits = std::mem::take(&mut self.awaits);
        let env = self.env.clone();
        let code = self.block_value(b);
        let mixed = b.stmts.iter().any(|s| match &s.kind {
            StmtKind::Expr(e, _) | StmtKind::Let(_, _, Some(e), _) => self.sc.reads(e).iter().any(|d| !self.sc.decls[*d].dynamic || self.env.get(d).is_some_and(|s| self.facts.mixed(&s.1))),
            _ => false,
        });
        self.env = env;
        let temps = std::mem::replace(&mut self.temps, temps);
        let is_async = std::mem::replace(&mut self.awaits, awaits);
        self.inline = was;
        self.awaits |= is_async;
        let (a, w) = if is_async { ("async ", "await ") } else { ("", "") };
        (format!("({}({}() => {{ {}{}}})())", w, a, declare(&temps), code), Rc::new(if mixed { Sym::Mixed } else { Sym::State }))
    }

    fn match_js(&mut self, e: &'a Expr, each: &mut dyn FnMut(&mut Self, &'a Expr) -> String) -> (String, Rc<Sym>) {
        let Kind::Match(subject, arms) = &e.kind else { unreachable!() };
        let server = !self.sc.dynamic(subject) && self.rust_of(subject).is_some();
        let pc = self.pc;
        let tmp = if server { None } else {
            self.apart = true;
            let s = self.matched(subject);
            self.apart = false;
            let from = self.from.take();
            for a in arms {
                self.bind_origin(&a.pat, from.clone());
            }
            let t = self.temp();
            Some((t, s))
        };
        let mut rest = pc;
        let mut out = String::new();
        let mut syms = Vec::new();
        for (i, a) in arms.iter().enumerate() {
            self.pc = rest;
            let wraps = self.wraps.len();
            let last = i + 1 == arms.len() && a.guard.is_none();
            let (js, f) = self.arm_test(a, subject, tmp.as_ref().map(|t| &t.0), last);
            self.pc = self.facts.bdd.and(rest, f);
            let v = match &a.body.kind {
                Kind::Block(b) if b.only().is_none() => self.block_js(b).0,
                _ => each(self, &a.body),
            };
            let s = self.sym(&a.body);
            self.wraps.truncate(wraps);
            syms.push((f, s));
            let nf = self.facts.bdd.not(f);
            rest = self.facts.bdd.and(rest, nf);
            if js == "true" {
                out.push_str(&v);
            } else {
                out.push_str(&format!("{} ? {} : ", js, v));
                if i + 1 == arms.len() {
                    out.push_str("null");
                }
            }
        }
        self.pc = pc;
        let mut sym = Rc::new(Sym::State);
        for (i, (f, s)) in syms.into_iter().rev().enumerate() {
            sym = if i == 0 { s } else { self.facts.join(f, &s, &sym) };
        }
        let js = match tmp {
            Some((t, s)) => format!("({} = {}, {})", t, s, out),
            None => format!("({})", out),
        };
        (js, sym)
    }

    /// The JavaScript of an expression by its kind, its parts translated each.
    fn plain_js(&mut self, e: &'a Expr) -> String {
        match &e.kind {
            Kind::Unary("-", x) => {
                let t = self.sc.ty(x);
                let x = self.js(x);
                if matches!(t, Ty::Int(..)) { format!("(0 - {})", x) } else { format!("(-{})", x) }
            }
            Kind::Unary("!", x) => match self.sc.ty(x) {
                Ty::Int(..) => self.err(e.span.start, "LYNRS012", "the browser can't run `!` on a number"),
                _ => format!("!{}", self.js(x)),
            },
            Kind::Unary(_, x) | Kind::Ref(_, x) | Kind::Paren(x) => self.js(x),
            Kind::Binary(op, a, b) => {
                let (ta, tb) = (self.sc.ty(a), self.sc.ty(b));
                let (ja, jb) = (self.js(a), self.js(b));
                self.binary_js(op, ja, &ta, jb, &tb, e.span.start)
            }
            Kind::Assign(..) => self.err(e.span.start, "LYNRS012", "an assignment gives no value: write it as a statement"),
            Kind::Range(Some(a), Some(b), incl) => {
                let (a, b) = (self.js(a), self.js(b));
                format!("{}({}, {}{})", self.helper("rs_range"), a, b, if *incl { " + 1" } else { "" })
            }
            Kind::Range(..) => self.err(e.span.start, "LYNRS012", "the browser needs both ends of a range"),
            Kind::Cast(x, t) => self.cast(x, t, e.span.start),
            Kind::Field(x, n) => {
                let t = self.sc.ty(x);
                let (x, from) = self.js_apart(x);
                if n.starts_with(|c: char| c.is_ascii_digit()) {
                    self.from = from;
                    match &mut self.from {
                        Some(o) if o.pair && n == "1" => o.pair = false,
                        Some(o) if o.pair => self.from = None,
                        _ => self.whole(),
                    }
                    return format!("{}[{}]", x, n);
                }
                if let Some(mut o) = from {
                    o.path.push(n.clone());
                    self.need_at(&o);
                    self.from = Some(o);
                }
                if t == Ty::Json {
                    return self.err(e.span.start, "LYNRS012", format!("a Json has no fields in Rust: write [\"{}\"]", n));
                }
                format!("{}.{}", x, n)
            }
            Kind::Index(x, i) => {
                let t = self.sc.ty(x);
                if let Kind::Range(a, b, incl) = &i.kind {
                    if !matches!(t, Ty::List(_)) {
                        return self.err(e.span.start, "LYNRS012", "the browser can't take bytes of a string: use .chars().skip(a).take(n).collect::<String>()");
                    }
                    let (x, from) = self.js_apart(x);
                    let a = a.as_ref().map_or("0".into(), |a| self.js(a));
                    let b = b.as_ref().map_or(String::new(), |b| format!(", {}{}", self.js(b), if *incl { " + 1" } else { "" }));
                    self.from = from;
                    return format!("{}.slice({}{})", x, a, b);
                }
                let (x, from) = self.js_apart(x);
                let i = self.js(i);
                self.from = from;
                if !matches!(t, Ty::List(_)) {
                    self.whole();
                }
                let opt = if t == Ty::Json { ", 1" } else { "" };
                format!("{}({}, {}{})", self.helper("rs_at"), x, i, opt)
            }
            Kind::Try(_) => self.err(e.span.start, "LYNRS012", "the browser can't run `?`: use match or if let"),
            Kind::Closure(ps, body) => self.closure(ps, body),
            Kind::Macro(n, args) => match n.as_str() {
                "format" => self.format(args, e.span.start),
                "cx" => {
                    let a: Vec<String> = args.iter().map(|a| self.js(a)).collect();
                    format!("{}({})", self.helper("cx"), a.join(", "))
                }
                _ => self.err(e.span.start, "LYNRS012", format!("the browser can't run {}!", n)),
            },
            Kind::OtherMacro(n, _) => self.err(e.span.start, "LYNRS012", format!("the browser can't run {}", if n.starts_with("b\"") { "a byte string".into() } else { format!("{}!", n) })),
            Kind::Array(es) => {
                let l: Vec<String> = es.iter().map(|x| self.js(x)).collect();
                format!("[{}]", l.join(", "))
            }
            Kind::Tuple(es) if es.is_empty() => "undefined".into(),
            Kind::Tuple(es) => {
                let l: Vec<String> = es.iter().map(|x| self.js(x)).collect();
                format!("[{}]", l.join(", "))
            }
            Kind::Repeat(x, n) => {
                let (x, n) = (self.js(x), self.js(n));
                format!("Array({}).fill({})", n, x)
            }
            Kind::Object(fs) => {
                let l: Vec<String> = fs.iter().map(|(k, v)| format!("{}: {}", js_str(k), self.attr_js(v))).collect();
                format!("{{ {} }}", l.join(", "))
            }
            Kind::Struct(p, fs, base) => {
                let name = p.last().unwrap();
                let Some(fields) = self.known.types.structs.get(name) else {
                    return self.err(e.span.start, "LYNRS012", format!("the browser doesn't know `{}`: declare the struct in a source file", name));
                };
                let mut parts = Vec::new();
                if let Some(b) = base {
                    let b = self.js(b);
                    parts.push(format!("...{}", b));
                }
                // (in the order of the declaration, as the server writes it)
                let given: Vec<(String, String)> = fs.iter().map(|(n, v)| (n.clone(), self.js(v))).collect();
                for (n, _) in fields {
                    if let Some((_, v)) = given.iter().find(|g| g.0 == *n) {
                        parts.push(format!("{}: {}", n, v));
                    }
                }
                format!("{{ {} }}", parts.join(", "))
            }
            Kind::Jsx(el) => self.element_js(el),
            Kind::Path(p) => match self.sc.resolve(&p[0], e.span.start).filter(|_| p.len() == 1) {
                Some(d) => self.name_js(d, e.span.start),
                None => self.path_js(p, e.span.start),
            },
            Kind::Call(f, args) => self.call(f, args, e),
            Kind::Method(x, n, types, args) => self.method(x, n, types.as_deref(), args, e),
            Kind::Return(_) | Kind::Break(_) | Kind::Continue => self.err(e.span.start, "LYNRS014", "this can't be followed inside an expression: write it as a statement"),
            Kind::For(..) | Kind::While(..) | Kind::Loop(_) => self.err(e.span.start, "LYNRS012", "a loop gives no value"),
            Kind::Let(..) => self.err(e.span.start, "LYNRS012", "`let` belongs in the condition of an `if`"),
            Kind::If(c, a, o) => {
                let wraps = self.wraps.len();
                let (jc, f) = self.cond(c);
                let pc = self.pc;
                self.pc = self.facts.bdd.and(pc, f);
                let ja = self.block_js(a).0;
                self.wraps.truncate(wraps);
                let nf = self.facts.bdd.not(f);
                self.pc = self.facts.bdd.and(pc, nf);
                let jo = o.as_ref().map_or("null".into(), |o| self.js(o));
                self.pc = pc;
                format!("({} ? {} : {})", jc, ja, jo)
            }
            Kind::Block(b) => self.block_js(b).0,
            Kind::Match(..) => self.match_js(e, &mut |em, x| em.js(x)).0,
            _ => self.err(e.span.start, "LYNRS012", "the browser can't run this"),
        }
    }

    fn path_js(&mut self, p: &[String], at: usize) -> String {
        if p.len() == 1 && matches!(p[0].as_str(), "window" | "document") {
            if !self.handler {
                return self.err(at, "LYNRS012", format!("`{}` is the browser's: only handlers have it", p[0]));
            }
            return p[0].clone();
        }
        if p.len() == 1 {
            if self.known.fns.contains_key(&p[0]) {
                return self.err(at, "LYNRS012", format!("`{}` runs on the server: call it in the event handler, {}(...)", p[0], p[0]));
            }
            return self.err(at, "LYNRS012", format!("the browser doesn't know `{}`", p[0]));
        }
        let (a, b) = (p[p.len() - 2].as_str(), p[p.len() - 1].as_str());
        if let Some(vs) = self.known.types.enums.get(a) {
            if vs.iter().any(|v| v == b) {
                return js_str(b);
            }
        }
        match (a, b) {
            ("i32", "MAX") => "2147483647".into(),
            ("i32", "MIN") => "(-2147483648)".into(),
            ("f64", "MAX") => "Number.MAX_VALUE".into(),
            ("f64", "INFINITY") => "Infinity".into(),
            ("f64", "NAN") => "NaN".into(),
            ("consts", "PI") => "Math.PI".into(),
            ("consts", "E") => "Math.E".into(),
            _ => self.err(at, "LYNRS012", format!("the browser doesn't know `{}`", p.join("::"))),
        }
    }

    fn binary_js(&mut self, op: &str, a: String, ta: &Ty, b: String, tb: &Ty, at: usize) -> String {
        let unsigned = matches!(ta, Ty::Int(true, _)) && matches!(tb, Ty::Int(..));
        let int = matches!(ta, Ty::Int(..)) || (*ta == Ty::Unknown && matches!(tb, Ty::Int(..)));
        match op {
            "==" | "!=" => {
                if ta.plain() && tb.plain() || ta.plain() && *tb == Ty::Unknown && *ta != Ty::Float || tb.plain() && *ta == Ty::Unknown && *tb != Ty::Float {
                    return format!("({} {}= {})", a, op, b);
                }
                let h = self.helper("rs_eq");
                format!("{}{}({}, {})", if op == "!=" { "!" } else { "" }, h, a, b)
            }
            "<" | ">" | "<=" | ">=" => {
                if matches!(ta, Ty::Opt(_) | Ty::Tuple(_) | Ty::List(_) | Ty::Struct(_) | Ty::Enum(_)) {
                    return self.err(at, "LYNRS012", format!("the browser can only compare numbers and strings with `{}`", op));
                }
                format!("({} {} {})", a, op, b)
            }
            "+" => {
                if matches!(ta, Ty::Bool | Ty::List(_) | Ty::Opt(_)) {
                    return self.err(at, "LYNRS012", "the browser can only add numbers and strings");
                }
                format!("({} + {})", a, b)
            }
            "-" if unsigned => format!("{}({}, {})", self.helper("rs_usub"), a, b),
            "-" => format!("({} - {})", a, b),
            "*" if int => format!("({} * {} + 0)", a, b),
            "*" => format!("({} * {})", a, b),
            "/" | "%" => match (ta, tb) {
                (Ty::Float, _) | (_, Ty::Float) => format!("({} {} {})", a, op, b),
                _ if int && (matches!(tb, Ty::Int(..)) || *ta != Ty::Unknown) => format!("{}({}, {})", self.helper(if op == "/" { "rs_idiv" } else { "rs_irem" }), a, b),
                _ => self.err(at, "LYNRS012", format!("the compiler can't tell whether `{}` is of whole numbers: write `as i64` or `as f64` after one of them", op)),
            },
            "&" if *ta == Ty::Bool => format!("({} && {})", a, b),
            "|" if *ta == Ty::Bool => format!("({} || {})", a, b),
            "^" if *ta == Ty::Bool => format!("({} !== {})", a, b),
            _ => self.err(at, "LYNRS012", format!("the browser can't run `{}`", op)),
        }
    }

    fn cast(&mut self, mut x: &'a Expr, to: &str, at: usize) -> String {
        let wanted = self.known.types.parse(to);
        // `n as u64 as i64`: only the last one's bits count, and a number beyond 2^53 on the way would lose some
        while let (Kind::Cast(y, t), Ty::Int(_, bits)) = (&x.bare().kind, &wanted) {
            match self.known.types.parse(t) {
                Ty::Int(_, b) if b >= *bits && matches!(self.sc.ty(y), Ty::Int(..)) => x = y,
                _ => break,
            }
        }
        let from = self.sc.ty(x);
        let js = self.js(x);
        if to.trim() == "f32" {
            return self.err(at, "LYNRS012", "the browser has no f32: use f64");
        }
        match (&from, &wanted) {
            (Ty::Int(..) | Ty::Float | Ty::Unknown | Ty::Event, Ty::Float) => js,
            (Ty::Bool, Ty::Int(..)) => format!("({} ? 1 : 0)", js),
            (Ty::Char, Ty::Int(_, 32..)) => format!("{}.codePointAt(0)", js),
            (Ty::Char, Ty::Int(unsigned, bits)) => format!("{}({}.codePointAt(0), {}, {})", self.helper("rs_cast"), js, bits, unsigned),
            // (every value of the one is one of the other)
            (Ty::Int(u, b), Ty::Int(unsigned, bits)) if (u == unsigned && b <= bits) || (*u && b < bits) => js,
            (Ty::Int(..), Ty::Int(unsigned, bits)) => format!("{}({}, {}, {})", self.helper("rs_cast"), js, bits, unsigned),
            (Ty::Float | Ty::Unknown | Ty::Event, Ty::Int(unsigned, bits)) => format!("{}({}, {}, {}, 1)", self.helper("rs_cast"), js, bits, unsigned),
            (Ty::Enum(_), Ty::Int(..)) => self.err(at, "LYNRS012", format!("the browser can't run `as {}` on an enum: write a `match` that gives the number of each", to)),
            (Ty::Str, Ty::Int(..) | Ty::Float) => self.err(at, "LYNRS012", format!("`as {}` doesn't read a text: {}(...) does", to, if wanted == Ty::Float { "parse_float" } else { "parse_int" })),
            (Ty::Int(..), Ty::Char) => format!("String.fromCodePoint({})", js),
            _ => self.err(at, "LYNRS012", format!("the browser can't run `as {}` here", to)),
        }
    }

    fn closure(&mut self, ps: &'a [Pat], body: &'a Expr) -> String {
        let pc = self.pc;
        let env = self.env.clone();
        let was = std::mem::replace(&mut self.inline, true);
        for p in ps {
            let mut names = Vec::new();
            p.names(&mut names);
            for (n, _) in names {
                if let Some(d) = self.decl_of(&n, p.span) {
                    let from = self.sc.decls[d].deps.clone();
                    let items = !self.sc.decls[d].dynamic || from.iter().any(|x| !self.sc.decls[*x].dynamic || self.env.get(x).is_some_and(|s| self.facts.mixed(&s.1)));
                    self.version(d, if items { Sym::Item } else { Sym::State });
                }
            }
        }
        let each = std::mem::replace(&mut self.each, true);
        let (js, is_async) = self.arrow(ps, body, "");
        self.each = each;
        self.inline = was;
        self.env = env;
        self.pc = pc;
        if is_async {
            return self.err(body.span.start, "LYNRS012", "a server function can't be called for each item inside an expression: use a `for` loop in the handler");
        }
        js
    }

    fn for_console(&mut self, name: &str, at: usize) -> String {
        self.err(at, "LYNRS011", format!("{}() has #[admin]: only the Admin Console calls it. Write a function for this page that does what its visitors may do", name))
    }

    fn rpc(&mut self, name: &str, args: &'a [Expr], at: usize) -> String {
        if self.known.admin.contains(name) {
            return self.for_console(name, at);
        }
        let want = self.known.fns[name].clone();
        if want.len() != args.len() {
            return self.err(at, "LYNRS012", format!("{}() takes {} value{}, and {} given", name, want.len(), if want.len() == 1 { "" } else { "s" }, args.len()));
        }
        let mut list = Vec::new();
        for (a, t) in args.iter().zip(&want) {
            let (wt, gt) = (self.known.types.parse(t), self.sc.ty(a));
            self.check_types(&wt, &gt, &format!("{}'s parameter", name), a);
            list.push(self.js(a));
        }
        self.out.rpcs.insert(name.to_string());
        self.out.features.server = true;
        self.awaits = true;
        format!("(await __lyn.callServer({}, [{}]))", js_str(name), list.join(", "))
    }

    fn call(&mut self, f: &'a Expr, args: &'a [Expr], e: &'a Expr) -> String {
        let at = e.span.start;
        let Kind::Path(p) = &f.kind else { return self.err(at, "LYNRS012", "the browser can't call this") };
        let name = p.last().unwrap().as_str();
        if p.len() == 1 {
            if let Some(d) = self.sc.resolve(name, f.span.start) {
                if self.sc.decls[d].kind == DeclKind::Runner {
                    if !self.handler {
                        return self.err(at, "LYNRS012", format!("`{}` starts a request: call it in an event handler", name));
                    }
                    let mut list = vec![self.sc.decls[d].runner.to_string()];
                    list.extend(args.iter().map(|a| self.js(a)));
                    self.awaits = true;
                    return format!("(await __s.__call({}))", list.join(", "));
                }
                if self.sc.decls[d].closure.is_none() {
                    return self.err(at, "LYNRS012", format!("`{}` isn't a function", name));
                }
                let js = self.name_js(d, f.span.start);
                if self.acting_closures.contains(&d) && !self.handler {
                    return self.err(at, "LYNRS012", format!("`{}` changes state or calls the server: it can only be called by an event handler", name));
                }
                let list: Vec<String> = args.iter().map(|a| self.js(a)).collect();
                if self.async_closures.contains(&d) {
                    self.awaits = true;
                    return format!("(await {}({}))", js, list.join(", "));
                }
                return format!("{}({})", js, list.join(", "));
            }
            if self.known.fns.contains_key(name) {
                if !self.handler {
                    return self.err(at, "LYNRS012", format!("{}() runs on the server, and what it is given here depends on state: call it in the event handler and keep the result in a state", name));
                }
                return self.rpc(name, args, at);
            }
            if let Some((_, _)) = self.known.comps.get(name).map(|c| (c.file, 0)) {
                return self.err(at, "LYNRS013", format!("{} is a component: the browser can't render it", name));
            }
        }
        if p.len() > 1 {
            let of = p[p.len() - 2].as_str();
            match (of, name) {
                ("String", "new") => return "\"\"".into(),
                ("Vec", "new") | ("Vec", "with_capacity") => return "[]".into(),
                ("String", "from") => {
                    let t = args.first().map_or(Ty::Unknown, |a| self.sc.ty(a));
                    let a = args.first().map_or("\"\"".into(), |a| self.js(a));
                    return if t == Ty::Str || t == Ty::Char { a } else { format!("{}({})", self.helper("rs_disp"), a) };
                }
                ("Page", "redirect") if self.handler => {
                    let u = args.first().map_or("\"/\"".into(), |a| self.js(a));
                    return format!("__lyn.navigate({}, {{ replace: true, sameOrigin: true }})", u);
                }
                ("Page", "path") => return format!("{}()", self.helper("page_path")),
                ("Page", "query") => {
                    let t = args.get(1).map_or(Ty::Unknown, |a| self.sc.ty(a));
                    let l: Vec<String> = args.iter().map(|a| self.js(a)).collect();
                    let read = self.helper("page_query");
                    let or = l.get(1).cloned().unwrap_or_else(|| "\"\"".into());
                    // (by the rules of `QueryOr` in rt.rs)
                    let typed = match t {
                        Ty::Int(unsigned, bits) => {
                            let (lo, hi) = match (unsigned, bits) {
                                (_, 64..) | (_, 0) => (if unsigned { "0" } else { "-1e15" }.to_string(), "1e15".to_string()),
                                (true, b) => ("0".into(), ((1u64 << b) - 1).to_string()),
                                (false, b) => (format!("-{}", 1u64 << (b - 1)), ((1u64 << (b - 1)) - 1).to_string()),
                            };
                            format!("/^-?\\d{{1,15}}$/.test(v) && +v >= {} && +v <= {} ? +v : d", lo, hi)
                        }
                        Ty::Float => "/^-?\\d+(\\.\\d+)?$/.test(v) && v.length <= 40 ? +v : d".into(),
                        Ty::Bool => "v === \"true\" || v === \"1\" || v !== \"false\" && v !== \"0\" && d".into(),
                        _ => return format!("{}({})", read, l.join(", ")),
                    };
                    return format!("((v, d) => {})({}({}, \"\"), {})", typed, read, l.first().cloned().unwrap_or_default(), or);
                }
                ("Node", "empty") => return "null".into(),
                ("cmp", "max" | "min") => {}
                _ => return self.err(at, "LYNRS012", format!("the browser can't run {}(): call a server function of yours that does", p.join("::"))),
            }
        }
        let types: Vec<Ty> = args.iter().map(|a| self.sc.ty(a)).collect();
        let list: Vec<String> = args.iter().map(|a| self.js(a)).collect();
        let a = |i: usize| list.get(i).cloned().unwrap_or_else(|| "null".into());
        let t = |i: usize| types.get(i).cloned().unwrap_or(Ty::Unknown);
        let count = |n: usize| list.len() == n;
        match name {
            "Some" if count(1) => a(0),
            "Ok" if count(1) => format!("{{ Ok: {} }}", a(0)),
            "Err" if count(1) => format!("{{ Err: {} }}", a(0)),
            "max" | "min" if count(2) => match t(0) {
                Ty::Str => format!("({} {} {} ? {} : {})", a(0), if name == "max" { ">" } else { "<" }, a(1), a(0), a(1)),
                _ => format!("Math.{}({}, {})", name, a(0), a(1)),
            },
            "len" if count(1) => self.len(&a(0), &t(0)),
            "map" if count(2) => format!("{}.map({})", a(0), a(1)),
            "filter" if count(2) => format!("{}.filter({})", a(0), a(1)),
            "parse_int" if count(1) => format!("{}({})", self.helper("rs_int"), a(0)),
            "parse_float" if count(1) => format!("{}({})", self.helper("rs_num"), a(0)),
            "number_format" if count(2) => format!("{}({}, {})", self.helper("rs_group"), a(0), a(1)),
            "ucfirst" if count(1) => format!("{}({})", self.helper("rs_first_up"), a(0)),
            "url_encode" if count(1) => format!("{}({})", self.helper("rs_url"), a(0)),
            "cx" => format!("{}({})", self.helper("cx"), list.join(", ")),
            "is_allowed" if count(1) => format!("{}({})", self.helper("is_allowed"), a(0)),
            "navigate" if count(1) && self.handler => format!("__lyn.navigate({})", a(0)),
            "load_page" if count(1) && self.handler => format!("__lyn.navigate({}, {{ reload: true }})", a(0)),
            "push_url" if count(1) && self.handler => format!("__lyn.navigate({}, {{ shallow: true }})", a(0)),
            "replace_url" if count(1) && self.handler => format!("__lyn.navigate({}, {{ shallow: true, replace: true }})", a(0)),
            "alert" if count(1) && self.handler => format!("window.alert({})", a(0)),
            "confirm" if count(1) && self.handler => format!("window.confirm({})", a(0)),
            _ => self.err(at, "LYNRS012", format!("the browser doesn't know {}(): it isn't a function of the project's source files, nor one of those Lyn has for browser code", p.join("::"))),
        }
    }

    /// Says what the parameter of a closure is part of.
    fn give(&mut self, args: &'a [Expr], param: usize, from: &Option<Origin>) {
        for a in args {
            if let Kind::Closure(ps, _) = &a.bare().kind {
                if let Some(p) = ps.get(param) {
                    self.bind_origin(p, from.clone());
                }
            } else if matches!(a.bare().kind, Kind::Path(_)) {
                // (a function given by its name gets all of it)
                if let Some(o) = from {
                    self.need_all(o);
                }
            }
        }
    }

    fn len(&mut self, js: &str, t: &Ty) -> String {
        match t {
            Ty::List(_) | Ty::Iter(_) => format!("{}.length", js),
            _ => format!("{}({})", self.helper("rs_len"), js),
        }
    }

    fn iterable(&mut self, e: &'a Expr) -> String {
        match self.sc.ty(e) {
            Ty::Map(_) => {
                let js = self.js(e);
                self.whole();
                format!("Object.entries({})", js)
            }
            Ty::List(_) | Ty::Iter(_) => self.js(e),
            Ty::Opt(_) => {
                let js = self.js(e);
                let h = self.helper("rs_opt_list");
                format!("{}({})", h, js)
            }
            _ => {
                if !self.sc.dynamic(e) && self.rust_of(e).is_some() {
                    return self.js(e);
                }
                self.err(e.span.start, "LYNRS012", "the compiler can't tell what this goes over: declare its type (`let rows: Vec<Row> = ...`)")
            }
        }
    }

    #[allow(clippy::cognitive_complexity)]
    fn method(&mut self, x: &'a Expr, name: &str, types: Option<&str>, args: &'a [Expr], e: &'a Expr) -> String {
        let at = e.span.start;
        let t = self.sc.ty(x);
        // The event, and what it has
        if t == Ty::Event {
            let o = self.js(x);
            let l: Vec<String> = args.iter().map(|a| self.js(a)).collect();
            let n = match (name, l.len()) {
                ("len", 0) => return format!("{}.length", o),
                ("is_empty", 0) => return format!("({}.length === 0)", o),
                ("first", 0) => return format!("({}[0] ?? null)", o),
                ("get", 1) if self.sc.ty(&args[0]).is_num() => return format!("({}[{}] ?? null)", o, l[0]),
                ("prevent_default", _) => "preventDefault",
                ("stop_propagation", _) => "stopPropagation",
                ("set_data", _) => "setData",
                ("get_data", _) => "getData",
                (n, _) => n,
            };
            let js = format!("{}.{}({})", o, n, l.join(", "));
            if self.handler && (o.starts_with("window.") || o.starts_with("document.") || o == "window" || o == "document") {
                // (the browser's own functions may answer later)
                self.awaits = true;
                return format!("(await {})", js);
            }
            return js;
        }
        // An iterator over a range or a list, and what is made of it
        let iter = matches!(t, Ty::Iter(_));
        if iter || matches!(t, Ty::List(_)) {
            if let Some(js) = self.list_method(x, &t, name, types, args, e) {
                return js; // (which leaves what its items are part of)
            }
            return self.err(at, "LYNRS012", format!("the browser can't run .{}() on a list", name));
        }
        if name == "clone" || name == "to_owned" || name == "as_ref" || name == "as_deref" || name == "as_str" && t == Ty::Str || name == "borrow" {
            return self.through(x).0;
        }
        let ret = self.sc.ty(e);
        let (o, from) = match &t {
            Ty::Result(_) => (self.matched(x), None),
            Ty::Opt(_) => self.js_apart(x),
            _ => (self.js(x), None),
        };
        self.give(args, 0, &from);
        let l: Vec<String> = args.iter().map(|a| self.js(a)).collect();
        match name {
            "unwrap" | "expect" | "filter" | "cloned" | "copied" => self.from = from,
            "map" | "and_then" | "is_some_and" | "is_none_or" | "map_or" => {}
            _ => {
                self.from = from;
                self.whole();
            }
        }
        let a = |i: usize| l.get(i).cloned().unwrap_or_else(|| "null".into());
        let at0 = args.first().map_or(Ty::Unknown, |a| self.sc.ty(a));
        let h = |em: &mut Self, n: &str, rest: &[&str]| {
            let mut all = vec![o.clone()];
            all.extend(rest.iter().map(|s| s.to_string()));
            format!("{}({})", em.helper(n), all.join(", "))
        };
        match (&t, name, l.len()) {
            (_, "to_string", 0) => match &t {
                Ty::Str | Ty::Char => o,
                Ty::Float => h(self, "rs_disp", &["1"]),
                Ty::Opt(_) | Ty::Struct(_) | Ty::Tuple(_) | Ty::Map(_) => self.err(at, "LYNRS012", "the browser can't write this as a string"),
                _ => h(self, "rs_disp", &[]),
            },
            (Ty::Str, "into", 0) => o,
            // Strings
            (Ty::Str, "len", 0) => self.len(&o, &t),
            (Ty::Str, "is_empty", 0) => format!("({} === \"\")", o),
            (Ty::Str, "trim", 0) => format!("{}.trim()", o),
            (Ty::Str, "trim_start", 0) => format!("{}.trimStart()", o),
            (Ty::Str, "trim_end", 0) => format!("{}.trimEnd()", o),
            (Ty::Str | Ty::Char, "to_uppercase", 0) => format!("{}.toUpperCase()", o),
            (Ty::Str | Ty::Char, "to_lowercase", 0) => format!("{}.toLowerCase()", o),
            (Ty::Str, "to_ascii_uppercase", 0) => format!("{}.replace(/[a-z]/g, (c) => c.toUpperCase())", o),
            (Ty::Str, "to_ascii_lowercase", 0) => format!("{}.replace(/[A-Z]/g, (c) => c.toLowerCase())", o),
            (Ty::Str, "contains" | "starts_with" | "ends_with" | "replace" | "split" | "find" | "split_once", _) if !matches!(at0, Ty::Str | Ty::Char) => {
                self.err(at, "LYNRS012", format!("the browser can only run .{}() with a string or a character", name))
            }
            (Ty::Str, "contains", 1) => format!("{}.includes({})", o, a(0)),
            (Ty::Str, "starts_with", 1) => format!("{}.startsWith({})", o, a(0)),
            (Ty::Str, "ends_with", 1) => format!("{}.endsWith({})", o, a(0)),
            (Ty::Str, "replace", 2) => format!("{}.split({}).join({})", o, a(0), a(1)),
            (Ty::Str, "repeat", 1) => format!("{}.repeat({})", o, a(0)),
            (Ty::Str, "split", 1) => format!("{}.split({})", o, a(0)),
            (Ty::Str, "split_whitespace", 0) => format!("{}.split(/\\s+/).filter(Boolean)", o),
            (Ty::Str, "lines", 0) => h(self, "rs_lines", &[]),
            (Ty::Str, "chars", 0) => format!("Array.from({})", o),
            (Ty::Str | Ty::Char, "eq_ignore_ascii_case", 1) => {
                let low = |s: &str| format!("{}.replace(/[A-Z]/g, (c) => c.toLowerCase())", s);
                format!("({} === {})", low(&o), low(&a(0)))
            }
            (Ty::Str, "parse", 0) => match types.map(|t| self.known.types.parse(t)) {
                Some(Ty::Float) => h(self, "rs_parse_float", &[]),
                Some(Ty::Int(u, b)) => h(self, "rs_parse_int", &[&b.to_string(), &u.to_string()]),
                _ => self.err(at, "LYNRS012", "say what to read: .parse::<i64>() or .parse::<f64>()"),
            },
            // Options
            (Ty::Opt(_), "unwrap" | "expect", _) => h(self, "rs_unwrap", &[]),
            (Ty::Opt(_), "unwrap_or", 1) => format!("({} ?? {})", o, a(0)),
            (Ty::Opt(_), "unwrap_or_else", 1) => format!("({} ?? ({})())", o, a(0)),
            (Ty::Opt(_), "unwrap_or_default", 0) | (Ty::Result(_), "unwrap_or_default", 0) => {
                let d = match &ret {
                    Ty::Int(..) | Ty::Float => "0",
                    Ty::Str => "\"\"",
                    Ty::Bool => "false",
                    Ty::List(_) => "[]",
                    _ => return self.err(at, "LYNRS012", "the compiler doesn't know this type's default: use .unwrap_or(...)"),
                };
                if matches!(t, Ty::Opt(_)) { format!("({} ?? {})", o, d) } else { format!("(({}).Ok ?? {})", o, d) }
            }
            (Ty::Opt(_), "map" | "and_then", 1) => h(self, "rs_opt_map", &[&a(0)]),
            (Ty::Opt(_), "filter", 1) => h(self, "rs_opt_filter", &[&a(0)]),
            (Ty::Opt(_), "or_else", 1) => format!("({} ?? ({})())", o, a(0)),
            (Ty::Opt(_), "or", 1) => format!("({} ?? {})", o, a(0)),
            (Ty::Opt(_), "is_none_or", 1) => format!("(({}) == null || ({})({}))", o, a(0), o),
            (Ty::Opt(_), "map_or", 2) => format!("(({}) != null ? ({})({}) : {})", o, a(1), o, a(0)),
            (Ty::Opt(_), "is_some_and", 1) => format!("(({}) != null && ({})({}))", o, a(0), o),
            (Ty::Opt(_), "cloned" | "copied", 0) => o,
            // Results
            (Ty::Result(_), "is_ok", 0) => format!("(\"Ok\" in {})", o),
            (Ty::Result(_), "is_err", 0) => format!("(\"Err\" in {})", o),
            (Ty::Result(_), "ok", 0) => format!("(({}).Ok ?? null)", o),
            (Ty::Result(_), "unwrap_or", 1) => format!("(({}).Ok ?? {})", o, a(0)),
            (Ty::Result(_), "unwrap" | "expect", _) => h(self, "rs_unwrap_ok", &[]),
            // Numbers
            (Ty::Int(..) | Ty::Float, "abs", 0) => format!("Math.abs({})", o),
            (Ty::Int(..) | Ty::Float, "max" | "min", 1) => format!("Math.{}({}, {})", name, o, a(0)),
            (Ty::Int(..) | Ty::Float, "clamp", 2) => format!("Math.min({}, Math.max({}, {}))", a(1), a(0), o),
            (Ty::Int(..) | Ty::Float, "pow" | "powi" | "powf", 1) => format!("Math.pow({}, {})", o, a(0)),
            (Ty::Float, "floor" | "ceil" | "trunc" | "sqrt", 0) => format!("Math.{}({})", name, o),
            (Ty::Float, "round", 0) => h(self, "rs_round", &[]),
            (Ty::Float, "is_nan", 0) => format!("Number.isNaN({})", o),
            (Ty::Int(..), "signum", 0) => format!("Math.sign({})", o),
            (Ty::Int(..), "div_ceil", 1) => format!("Math.ceil({} / {})", o, a(0)),
            (Ty::Int(..), "abs_diff", 1) => format!("Math.abs({} - {})", o, a(0)),
            (Ty::Int(true, _), "saturating_sub", 1) => format!("Math.max(0, {} - {})", o, a(0)),
            (Ty::Int(false, _), "saturating_sub", 1) => format!("({} - {})", o, a(0)),
            (Ty::Int(..), "saturating_add", 1) => format!("({} + {})", o, a(0)),
            (Ty::Int(..), "rem_euclid", 1) => h(self, "rs_mod", &[&a(0)]),
            (Ty::Int(..), "is_positive", 0) => format!("({} > 0)", o),
            (Ty::Int(..), "is_negative", 0) => format!("({} < 0)", o),
            // Json and maps
            (Ty::Json | Ty::Map(_), "get", 1) => h(self, "rs_get", &[&a(0)]),
            (Ty::Map(_), "contains_key", 1) => format!("({} != null)", h(self, "rs_get", &[&a(0)])),
            (Ty::Map(_), "len", 0) => format!("Object.keys({}).length", o),
            (Ty::Map(_), "is_empty", 0) => format!("(Object.keys({}).length === 0)", o),
            (Ty::Map(_), "keys", 0) => format!("Object.keys({})", o),
            (Ty::Map(_), "values", 0) => format!("Object.values({})", o),
            (Ty::Map(_), "iter" | "into_iter", 0) => format!("Object.entries({})", o),
            (Ty::Json, "as_str", 0) => h(self, "rs_as", &["\"string\""]),
            (Ty::Json, "as_i64", 0) => h(self, "rs_as", &["\"whole\""]),
            (Ty::Json, "as_f64", 0) => h(self, "rs_as", &["\"number\""]),
            (Ty::Json, "as_bool", 0) => h(self, "rs_as", &["\"boolean\""]),
            (Ty::Json, "is_null", 0) => format!("({} == null)", o),
            (Ty::Json, "as_array", 0) => h(self, "rs_as", &["\"array\""]),
            (Ty::Unknown, _, _) => self.err(at, "LYNRS012", format!("the compiler doesn't know the type of what .{}() is called on, and the browser needs it: declare it (`{}`)", name, if matches!(name, "preventDefault" | "prevent_default" | "stopPropagation" | "stop_propagation") { "|e: Event| ..." } else { "let x: String = ...`, `|x: &str| ..." })),
            _ => self.err(at, "LYNRS012", format!("the browser can't run .{}() here: compute it on the server, in a `let` or a server function", name)),
        }
    }

    fn list_method(&mut self, x: &'a Expr, t: &Ty, name: &str, types: Option<&str>, args: &'a [Expr], e: &'a Expr) -> Option<String> {
        let at = e.span.start;
        let item = t.item();
        let (o, from) = self.js_apart(x);
        self.give(args, if name == "fold" { 1 } else { 0 }, &from);
        let l: Vec<String> = args.iter().map(|a| self.js(a)).collect();
        self.from = from;
        match name {
            "iter" | "into_iter" | "iter_mut" | "cloned" | "copied" | "by_ref" | "peekable" | "clone" | "to_vec" | "as_slice" | "as_ref" | "filter"
            | "rev" | "take" | "skip" | "step_by" | "find" | "first" | "next" | "last" | "get" | "nth" | "collect" => {}
            "enumerate" => {
                if let Some(o) = &mut self.from {
                    if o.pair {
                        self.whole();
                    } else {
                        o.pair = true;
                    }
                }
            }
            "map" | "filter_map" | "flat_map" | "any" | "all" | "position" | "fold" | "count" | "len" | "is_empty" => self.from = None,
            _ => self.whole(),
        }
        let a = |i: usize| l.get(i).cloned().unwrap_or_else(|| "null".into());
        let float = item == Ty::Float;
        Some(match (name, l.len()) {
            ("iter" | "into_iter" | "iter_mut" | "cloned" | "copied" | "by_ref" | "peekable" | "clone" | "to_vec" | "as_slice" | "as_ref", 0) => o,
            ("map", 1) => format!("{}.map((__x) => ({})(__x))", o, a(0)),
            ("filter", 1) => format!("{}.filter((__x) => ({})(__x))", o, a(0)),
            ("filter_map", 1) => format!("{}.map((__x) => ({})(__x)).filter((__x) => __x != null)", o, a(0)),
            ("flat_map", 1) => format!("{}.flatMap((__x) => ({})(__x))", o, a(0)),
            ("flatten", 0) => format!("{}.flat()", o),
            ("enumerate", 0) => format!("{}.map((__x, __i) => [__i, __x])", o),
            ("zip", 1) => format!("{}({}, {})", self.helper("rs_zip"), o, a(0)),
            ("chain", 1) => format!("[...{}, ...{}]", o, a(0)),
            ("rev", 0) => format!("[...{}].reverse()", o),
            ("take", 1) => format!("{}.slice(0, {})", o, a(0)),
            ("skip", 1) => format!("{}.slice({})", o, a(0)),
            ("step_by", 1) => format!("{}.filter((__x, __i) => __i % {} === 0)", o, a(0)),
            ("any", 1) => format!("{}.some((__x) => ({})(__x))", o, a(0)),
            ("all", 1) => format!("{}.every((__x) => ({})(__x))", o, a(0)),
            ("find", 1) => format!("({}.find((__x) => ({})(__x)) ?? null)", o, a(0)),
            ("position", 1) => format!("{}({}.findIndex((__x) => ({})(__x)))", self.helper("rs_found"), o, a(0)),
            ("fold", 2) => format!("{}.reduce((__a, __x) => ({})(__a, __x), {})", o, a(1), a(0)),
            ("count" | "len", 0) => format!("{}.length", o),
            ("is_empty", 0) => format!("({}.length === 0)", o),
            ("sum", 0) => {
                let t = types.map_or(item.clone(), |t| self.known.types.parse(t));
                if !t.is_num() {
                    return Some(self.err(at, "LYNRS012", "say what to add up: .sum::<i64>() or .sum::<f64>()"));
                }
                format!("{}.reduce((__a, __x) => __a + __x, 0)", o)
            }
            ("product", 0) if item.is_num() => format!("{}.reduce((__a, __x) => __a * __x, 1)", o),
            ("min" | "max", 0) if matches!(item, Ty::Int(..) | Ty::Str | Ty::Char) => format!("{}({}, {})", self.helper("rs_pick"), o, if name == "max" { 1 } else { -1 }),
            ("first" | "next", 0) => format!("({}[0] ?? null)", o),
            ("last", 0) => format!("({}.at(-1) ?? null)", o),
            ("get" | "nth", 1) => format!("({}[{}] ?? null)", o, a(0)),
            ("contains", 1) => {
                if item.plain() {
                    format!("{}.includes({})", o, a(0))
                } else {
                    let h = self.helper("rs_eq");
                    format!("{}.some((__x) => {}(__x, {}))", o, h, a(0))
                }
            }
            ("join", 1) if matches!(item, Ty::Str | Ty::Char) => format!("{}.join({})", o, a(0)),
            ("concat", 0) if item == Ty::Str => format!("{}.join(\"\")", o),
            ("collect", 0) => match types.map(|t| (self.known.types.parse(t), t)) {
                Some((Ty::Str, _)) => {
                    if !matches!(item, Ty::Str | Ty::Char) {
                        return Some(self.err(at, "LYNRS012", "only strings and characters can be collected into a String"));
                    }
                    format!("{}.join(\"\")", o)
                }
                Some((Ty::List(_), t)) if t.starts_with("Vec") => format!("{}.slice()", o),
                None if self.sc.wanted.get(&e.id) == Some(&Ty::Str) && matches!(item, Ty::Str | Ty::Char) => format!("{}.join(\"\")", o),
                None if matches!(self.sc.wanted.get(&e.id), Some(Ty::List(_))) => format!("{}.slice()", o),
                None => {
                    return Some(self.err(at, "LYNRS012", "say what to collect into: .collect::<Vec<_>>() or .collect::<String>()"));
                }
                _ => return Some(self.err(at, "LYNRS012", "the browser can collect into a Vec or a String")),
            },
            ("to_string", 0) if false && float => return None,
            _ => return None,
        })
    }

    /// `format!("...", args)`
    fn format(&mut self, args: &'a [Expr], at: usize) -> String {
        let Some(Expr { kind: Kind::Str(t), span, .. }) = args.first() else {
            return if args.is_empty() { "\"\"".into() } else { self.err(at, "LYNRS012", "the first argument is the text, in quotes") };
        };
        let (list, named) = named_args(&args[1..]);
        let mut parts: Vec<String> = Vec::new();
        let mut text = String::new();
        let mut next = 0;
        let mut it = t.chars().peekable();
        while let Some(c) = it.next() {
            match c {
                '{' if it.peek() == Some(&'{') => {
                    it.next();
                    text.push('{');
                }
                '}' => {
                    if it.peek() == Some(&'}') {
                        it.next();
                    }
                    text.push('}');
                }
                '{' => {
                    let mut spec = String::new();
                    for c in it.by_ref() {
                        if c == '}' {
                            break;
                        }
                        spec.push(c);
                    }
                    let (what, how) = spec.split_once(':').unwrap_or((&spec, ""));
                    let what = what.trim();
                    let (js, ty) = if what.is_empty() || what.bytes().all(|b| b.is_ascii_digit()) {
                        let i = if what.is_empty() { next += 1; next - 1 } else { what.parse().unwrap_or(usize::MAX) };
                        let Some(e) = list.get(i) else {
                            return self.err(at, "LYNRS012", "this has fewer values than its text asks for");
                        };
                        (self.js(e), self.sc.ty(e))
                    } else if let Some((_, e)) = named.iter().find(|(n, _)| *n == what) {
                        (self.js(e), self.sc.ty(e))
                    } else {
                        match self.sc.resolve(what, span.start) {
                            Some(d) if self.sc.decls[d].dynamic || self.sc.resolve(what, self.point) != Some(d) => {
                                let js = self.name_js(d, span.start);
                                self.whole();
                                (js, self.sc.decls[d].ty.clone())
                            }
                            Some(d) => {
                                let ty = self.sc.decls[d].ty.clone();
                                (self.named_value(what, d, span.start), ty)
                            }
                            None => return self.err(at, "LYNRS012", format!("`{}` isn't a local of this component", what)),
                        }
                    };
                    if !text.is_empty() {
                        parts.push(js_str(&std::mem::take(&mut text)));
                    }
                    let shown = self.shown(js, &ty, how.trim(), at);
                    parts.push(shown);
                }
                c => text.push(c),
            }
        }
        if !text.is_empty() || parts.is_empty() {
            parts.push(js_str(&text));
        }
        if !parts[0].starts_with('"') {
            parts.insert(0, "\"\"".into());
        }
        format!("({})", parts.join(" + "))
    }

    /// A value of the server's by its name alone, as in `format!("{name}")`.
    fn named_value(&mut self, name: &str, d: usize, pos: usize) -> String {
        let writes = self.sc.decls[d].writes.iter().filter(|w| **w < pos).count();
        let key = format!("{}${}.{}", name, d, writes);
        let k = *self.value_keys.entry(key).or_insert_with(|| {
            self.values.push(Value { risky: false, need: Need::default() });
            self.values.len() - 1
        });
        self.values[k].need.all = true;
        self.op(false, k, format!("\u{2}lyn::rt::to_json(&({}))\u{3}", name), pos);
        self.read(What::Value(k), pos);
        format!("__p.v{}", k)
    }

    fn shown(&mut self, js: String, ty: &Ty, how: &str, at: usize) -> String {
        let float = *ty == Ty::Float;
        let mut how = how;
        // [[fill]align][+][0][width][.precision][type]
        let mut fill = ' ';
        let mut align = None;
        let mut cs = how.chars();
        let (c0, c1) = (cs.next(), cs.next());
        if let (Some(f), Some(a @ ('<' | '>' | '^'))) = (c0, c1) {
            fill = f;
            align = Some(a);
            how = &how[f.len_utf8() + 1..];
        } else if let Some(a @ ('<' | '>' | '^')) = c0 {
            align = Some(a);
            how = &how[1..];
        }
        let zero = how.starts_with('0') && how.len() > 1;
        if zero {
            how = &how[1..];
        }
        let digits: String = how.chars().take_while(char::is_ascii_digit).collect();
        how = &how[digits.len()..];
        let mut precision = None;
        if let Some(r) = how.strip_prefix('.') {
            let p: String = r.chars().take_while(char::is_ascii_digit).collect();
            precision = p.parse::<usize>().ok();
            how = &r[p.len()..];
        }
        if !how.is_empty() || (precision.is_some() && !float && *ty != Ty::Unknown) {
            return self.err(at, "LYNRS012", "the browser can't write a value that way: it knows {}, {:.2} of an f64, and widths like {:>8} and {:03}");
        }
        if matches!(ty, Ty::Opt(_) | Ty::List(_) | Ty::Iter(_) | Ty::Struct(_) | Ty::Tuple(_) | Ty::Enum(_) | Ty::Map(_) | Ty::Node | Ty::Result(_)) {
            return self.err(at, "LYNRS012", "this value can't be written with {}");
        }
        let mut js = match (precision, ty) {
            (Some(p), _) => format!("{}({}, {})", self.helper("rs_fixed"), js, p),
            (None, Ty::Str | Ty::Char) => js,
            (None, _) if float => format!("{}({}, 1)", self.helper("rs_disp"), js),
            _ => format!("{}({})", self.helper("rs_disp"), js),
        };
        if let Ok(w) = digits.parse::<usize>() {
            let a = align.unwrap_or(if ty.is_num() { '>' } else { '<' });
            js = format!("{}({}, {}, \"{}\", {}, {})", self.helper("rs_pad"), js, w, a, js_str(&fill.to_string()), zero && ty.is_num());
        }
        js
    }
}

fn soften(s: &Rc<Sym>) -> Rc<Sym> {
    match &**s {
        Sym::Item => Rc::new(Sym::State),
        Sym::Ite(c, a, b) => Rc::new(Sym::Ite(*c, soften(a), soften(b))),
        _ => s.clone(),
    }
}

fn is_markup(t: &Ty) -> bool {
    match t {
        Ty::Node => true,
        Ty::List(t) | Ty::Iter(t) | Ty::Opt(t) => is_markup(t),
        _ => false,
    }
}

/// The same for everyone: written in the browser's code rather than sent.
fn constant(e: &Expr) -> bool {
    match &e.kind {
        Kind::Int(_) | Kind::Float(_) | Kind::Str(_) | Kind::Char(_) | Kind::Bool(_) => true,
        Kind::Paren(x) | Kind::Ref(_, x) | Kind::Unary("-", x) => constant(x),
        Kind::Array(es) | Kind::Tuple(es) => es.iter().all(constant),
        Kind::Method(x, m, _, a) => a.is_empty() && matches!(m.as_str(), "to_string" | "to_owned" | "into") && matches!(x.kind, Kind::Str(_)),
        Kind::Path(p) => p.len() == 1 && p[0] == "None",
        Kind::Call(f, args) => {
            let Kind::Path(p) = &f.kind else { return false };
            let name = p.last().map_or("", String::as_str);
            let of = if p.len() > 1 { p[p.len() - 2].as_str() } else { "" };
            matches!((of, name), ("Vec", "new") | ("String", "new") | ("String", "from") | ("Node", "empty") | ("", "Some")) && args.iter().all(constant)
        }
        _ => false,
    }
}

fn join_tests(a: String, b: String) -> String {
    match (a.as_str(), b.as_str()) {
        ("true", _) => b,
        (_, "true") => a,
        _ => format!("{} && {}", a, b),
    }
}

fn irrefutable(p: &Pat) -> bool {
    match &p.kind {
        PatKind::Wild | PatKind::Rest | PatKind::Bind(_, _, None) => true,
        PatKind::Bind(_, _, Some(p)) | PatKind::Ref(p) => irrefutable(p),
        PatKind::Tuple(ps) => ps.iter().all(irrefutable),
        PatKind::Struct(_, fs) => fs.iter().all(|(_, p)| irrefutable(p)),
        _ => false,
    }
}

fn binds(p: &Pat) -> bool {
    let mut n = Vec::new();
    p.names(&mut n);
    !n.is_empty()
}

fn has_literal(p: &Pat) -> bool {
    match &p.kind {
        PatKind::Lit(_) => true,
        PatKind::TupleStruct(_, ps) | PatKind::Tuple(ps) | PatKind::Or(ps) => ps.iter().any(has_literal),
        _ => false,
    }
}

fn declare(temps: &[String]) -> String {
    if temps.is_empty() { String::new() } else { format!("let {}; ", temps.join(", ")) }
}

fn answer(v: usize, yes: String, no: String) -> String {
    match (yes.as_str(), no.as_str()) {
        ("true", "false") => format!("__p.c{}", v),
        ("false", "true") => format!("!__p.c{}", v),
        _ => format!("(__p.c{} ? {} : {})", v, yes, no),
    }
}

fn guard_mark(ids: &[usize]) -> String {
    format!("\u{1}{}\u{1}", ids.iter().map(|d| d.to_string()).collect::<Vec<_>>().join(","))
}

pub fn dom_event(name: &str) -> String {
    match name[2..].to_ascii_lowercase().as_str() {
        "doubleclick" => "dblclick".into(),
        n => n.into(),
    }
}

pub fn line_of(src: &str, at: usize) -> usize {
    src.as_bytes()[..at.min(src.len())].iter().filter(|b| **b == b'\n').count() + 1
}
